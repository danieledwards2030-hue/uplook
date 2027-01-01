//! Settings page: account & plan, notifications, background recording, and about.
//! No empty or "coming soon" sections.

use crate::account::AccountFeed;
use crate::alerts::Alerts;
#[cfg(not(target_os = "macos"))]
use crate::export::save_export;
use crate::export::{ExportDataset, ExportFormat, build_export};
#[cfg(target_os = "macos")]
use crate::export::{pick_save_path, suggested_filename, write_export_to_path};
use crate::look::{
    ThemeMode, amber, card, critical, fact, good, muted, outline, outlined_button, primary_button,
    sample_data_note, save_theme_mode, segmented_control, status_text, surface, text, text_button,
    time_since,
};
use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use uplook_cloud::ServiceLine;
use uplook_recorder::rules::{ReleaseBatchResult, RulePausedDevice, paused_by_rules};
use uplook_recorder::{Report, Store, autostart};

pub enum SettingsAction {
    None,
    OpenPlan,
    OpenDishSettings,
    OpenRouterSettings,
    SignOutConfirmed,
    BeginRestore {
        backup_dir: PathBuf,
        dst_folder: PathBuf,
        include_history: bool,
    },
    EnterDemo,
    ExitDemo,
}

enum ExportMsg {
    Copied { content: String, count: usize },
    Status { ok: bool, message: String },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReleaseIntent {
    SignOut,
    TurnOffRecording,
}

type RecorderCheck = (
    Option<Report>,
    bool,
    Option<uplook_recorder::notify::NotifyAuthStatus>,
);

#[derive(Default)]
pub struct Settings {
    confirm_signout: bool,
    release_intent: Option<ReleaseIntent>,
    paused_devices: Vec<RulePausedDevice>,
    release_error: Option<String>,
    release_rx: Option<Receiver<ReleaseBatchResult>>,
    recorder_problem: Option<String>,
    folder: Option<PathBuf>,
    report: Report,
    running: bool,
    checked_ms: Option<f64>,
    checking: Option<Receiver<RecorderCheck>>,
    #[cfg(all(target_os = "macos", feature = "app-store"))]
    auth_status: Option<uplook_recorder::notify::NotifyAuthStatus>,
    export_dataset: ExportDataset,
    export_format: ExportFormat,
    export_status: Option<(bool, String)>,
    export_rx: Option<Receiver<ExportMsg>>,
    export_busy: bool,
    quiet_hours: uplook_recorder::notify::QuietHours,
    quiet_start_draft: String,
    quiet_end_draft: String,
    quiet_status: Option<(bool, String)>,
    backup_include_history: bool,
    backup_busy: bool,
    backup_rx: Option<Receiver<Result<(String, bool), String>>>,
    inspect_rx: Option<Receiver<Result<uplook_recorder::backup::BackupPreview, String>>>,
    backup_status: Option<(bool, String)>,
    restore_preview: Option<uplook_recorder::backup::BackupPreview>,
    restore_include_history: bool,
    health_report: crate::export::HealthReportModal,
    #[cfg(not(target_os = "macos"))]
    restore_path_draft: String,
    #[cfg(not(target_os = "macos"))]
    restore_picker_open: bool,
    #[cfg(not(target_os = "macos"))]
    restore_downloads: Vec<PathBuf>,
    #[cfg(not(target_os = "macos"))]
    restore_downloads_rx: Option<Receiver<Vec<PathBuf>>>,
    #[cfg(all(target_os = "macos", not(feature = "app-store")))]
    prepare_move_rx: Option<Receiver<Result<(), String>>>,
    #[cfg(all(target_os = "macos", not(feature = "app-store")))]
    prepare_move_status: Option<(bool, String)>,
}

#[cfg(target_os = "macos")]
fn pick_backup_folder(title: &str, prompt: &str) -> Option<PathBuf> {
    use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{MainThreadMarker, NSString};

    let mtm = MainThreadMarker::new()?;
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(false);
    panel.setCanChooseDirectories(true);
    panel.setAllowsMultipleSelection(false);
    panel.setTitle(Some(&NSString::from_str(title)));
    panel.setPrompt(Some(&NSString::from_str(prompt)));
    if panel.runModal() != NSModalResponseOK {
        return None;
    }
    let url = panel.URL()?;
    let path = url.path()?;
    Some(PathBuf::from(path.to_string()))
}

#[cfg(not(target_os = "macos"))]
fn default_downloads_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    let downloads = home.join("Downloads");
    Some(if downloads.is_dir() { downloads } else { home })
}

#[cfg(not(target_os = "macos"))]
fn list_downloads_backups() -> Vec<PathBuf> {
    let Some(dir) = default_downloads_dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            (name.starts_with("uplook-backup-")
                && p.is_dir()
                && p.join(uplook_recorder::backup::MANIFEST_FILE).is_file())
            .then_some(p)
        })
        .collect();
    found.sort();
    found.reverse();
    found
}

fn format_minute_hhmm(min: u16) -> String {
    format!("{:02}:{:02}", (min / 60).min(23), min % 60)
}

fn parse_minute_hhmm(text: &str) -> Option<u16> {
    let (h, m) = text.trim().split_once(':')?;
    let hour: u16 = h.trim().parse().ok()?;
    let min: u16 = m.trim().parse().ok()?;
    (hour <= 23 && min <= 59).then_some(hour * 60 + min)
}

impl Settings {
    pub fn new() -> Self {
        let qh = uplook_recorder::notify::load_quiet_hours();
        let quiet_start_draft = format_minute_hhmm(qh.start_minute);
        let quiet_end_draft = format_minute_hhmm(qh.end_minute);
        Self {
            folder: uplook_recorder::folder().ok(),
            quiet_hours: qh,
            quiet_start_draft,
            quiet_end_draft,
            backup_include_history: true,
            restore_include_history: true,
            ..Self::default()
        }
    }

    fn refresh_recorder(&mut self, ctx: &egui::Context) {
        if let Some((report, running, _auth_status)) =
            self.checking.as_ref().and_then(|c| c.try_recv().ok())
        {
            self.checking = None;
            self.report = report.unwrap_or_else(|| self.report.clone());
            self.running = running;
            #[cfg(all(target_os = "macos", feature = "app-store"))]
            {
                self.auth_status = _auth_status;
            }
        }
        let now = crate::feed::now_ms();
        if self.checked_ms.is_some_and(|at| now - at < 10_000.0) {
            return;
        }
        self.checked_ms = Some(now);
        let Some(folder) = self.folder.clone() else {
            return;
        };
        // The recorder may be writing, which can take a moment to wait out.
        let (send, checking) = channel();
        self.checking = Some(checking);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let report = Store::open_readonly(&folder)
                .ok()
                .map(|store| Report::read(&store));
            let auth_status = if cfg!(all(target_os = "macos", feature = "app-store")) {
                uplook_recorder::notify::load_auth_status(&folder)
            } else {
                None
            };
            let _ = send.send((report, uplook_recorder::is_running(&folder), auth_status));
            ctx.request_repaint();
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        signed_in: bool,
        login_expired: bool,
        demo_mode: bool,
        persist_prefs: bool,
        dish_id: Option<&str>,
        dish_name: Option<&str>,
        history_folder: Option<&Path>,
        plan: Option<&ServiceLine>,
        alerts: &mut Alerts,
        theme_mode: &mut ThemeMode,
        account: Option<&AccountFeed>,
    ) -> SettingsAction {
        if !demo_mode && !self.backup_busy {
            self.refresh_recorder(ui.ctx());
        }
        let can_save_prefs = !demo_mode && persist_prefs;
        if let Some(rx) = &self.export_rx {
            match rx.try_recv() {
                Ok(ExportMsg::Copied { content, count }) => {
                    ui.ctx().copy_text(content);
                    self.export_status =
                        Some((true, format!("Copied {count} row(s) to clipboard.")));
                    self.export_rx = None;
                    self.export_busy = false;
                }
                Ok(ExportMsg::Status { ok, message }) => {
                    self.export_status = Some((ok, message));
                    self.export_rx = None;
                    self.export_busy = false;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.export_status = Some((false, "Export failed unexpectedly.".into()));
                    self.export_rx = None;
                    self.export_busy = false;
                }
            }
        }
        let mut action = SettingsAction::None;

        egui::ScrollArea::vertical().show(ui, |ui| {
            if !signed_in && !login_expired {
                sample_data_note(ui);
                ui.add_space(10.0);
            }

            // Account & plan
            card(ui, "Account & plan", |ui| {
                if demo_mode {
                    if let Some(name) = dish_name {
                        fact(ui, "Demo dish", name, text());
                    }
                    fact(ui, "Plan", "Residential Unlimited (Demo)", text());
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        if primary_button(ui, "Open plan").clicked() {
                            action = SettingsAction::OpenPlan;
                        }
                        if outlined_button(ui, "Exit demo mode").clicked() {
                            action = SettingsAction::ExitDemo;
                        }
                    });
                } else if signed_in {
                    if let Some(name) = dish_name {
                        fact(ui, "Active dish", name, text());
                    }
                    let plan_name = plan
                        .and_then(|l| {
                            l.plan["subscription"]["productDescription"]
                                .as_str()
                                .or_else(|| l.plan["displayName"].as_str())
                        })
                        .unwrap_or("Loading…");
                    fact(ui, "Plan", plan_name, text());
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
                            "Your Starlink login has expired, so background recording is waiting. \
                             Use Sign in again in the top bar to reconnect.",
                        )
                        .color(amber())
                        .size(13.0),
                    );
                    ui.add_space(8.0);
                    if outlined_button(ui, "Sign out").clicked() {
                        self.confirm_signout = true;
                    }
                } else {
                    ui.label(
                        RichText::new(
                            "You are viewing sample data. Use Sign in in the top bar to connect \
                             your Starlink account and view your plan.",
                        )
                        .color(muted())
                        .size(13.0),
                    );
                    ui.add_space(8.0);
                    if outlined_button(ui, "Try demo mode").clicked() {
                        action = SettingsAction::EnterDemo;
                    }
                }
            });

            ui.add_space(12.0);

            // Dish settings & Router settings (Part 5A/5B)
            card(ui, "Dish settings", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(
                            "Snow melt, sleep schedule, software updates, and dish maintenance for the active dish.",
                        )
                        .color(muted())
                        .size(13.0),
                    );
                    if outlined_button(ui, "Dish settings").clicked() {
                        action = SettingsAction::OpenDishSettings;
                    }
                });
            });

            ui.add_space(12.0);

            card(ui, "Router settings", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(
                            "Router details, reboot, and redacted debug data for the active dish's main router.",
                        )
                        .color(muted())
                        .size(13.0),
                    );
                    if outlined_button(ui, "Router settings").clicked() {
                        action = SettingsAction::OpenRouterSettings;
                    }
                });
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
                } else if cfg!(all(target_os = "macos", feature = "app-store")) {
                    "Shared with the alert bell. Only Uplook Recorder sends system notifications while background recording is on."
                } else {
                    "Shared with the alert bell. Notifications are throttled per alert across both the app and background recorder."
                };
                ui.add_space(4.0);
                ui.label(RichText::new(note).color(muted()).size(12.0));
                #[cfg(all(target_os = "macos", feature = "app-store"))]
                if !demo_mode && let Some(folder) = &self.folder {
                    let rec_off = autostart::is_off(folder);
                    let mut show_allow = false;
                    if rec_off {
                        ui.add_space(4.0);
                        status_text(
                            ui,
                            amber(),
                            "Notifications need background recording to be turned on.",
                        );
                    } else if let Some(st) = &self.auth_status {
                        ui.add_space(4.0);
                        let color = match st.status.as_str() {
                            "Authorized" | "Provisional" => good(),
                            "Denied" => critical(),
                            _ => amber(),
                        };
                        let text = match &st.error {
                            Some(err) => format!("Uplook Recorder: {} ({err})", st.status),
                            None => format!("Uplook Recorder: {}", st.status),
                        };
                        status_text(ui, color, &text);
                        if enabled && st.status == "Not determined" {
                            show_allow = true;
                        }
                    } else if enabled {
                        ui.add_space(4.0);
                        status_text(ui, muted(), "Checking permission with Uplook Recorder…");
                    }
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        if show_allow && primary_button(ui, "Allow notifications").clicked() {
                            uplook_recorder::notify::request_auth_via_recorder(folder);
                            self.checked_ms = None;
                        }
                        if outlined_button(ui, "Open System Settings").clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(
                                "x-apple.systempreferences:com.apple.Notifications-Settings.extension",
                            ));
                        }
                    });
                }
                ui.add_space(10.0);
                ui.separator();
                ui.add_space(8.0);
                let mut qh_enabled = self.quiet_hours.enabled;
                if ui
                    .checkbox(&mut qh_enabled, "Silence notifications during quiet hours")
                    .changed()
                {
                    self.quiet_hours.enabled = qh_enabled;
                    self.quiet_status = if can_save_prefs {
                        match uplook_recorder::notify::save_quiet_hours(&self.quiet_hours) {
                            Ok(()) => Some((true, "Quiet hours updated.".into())),
                            Err(e) => Some((false, e)),
                        }
                    } else {
                        Some((true, "Quiet hours updated for this session only.".into()))
                    };
                }
                if self.quiet_hours.enabled {
                    ui.add_space(4.0);
                    if uplook_recorder::notify::in_quiet_hours(
                        &self.quiet_hours,
                        crate::feed::now_ms(),
                    ) {
                        status_text(ui, amber(), "Quiet hours active right now.");
                        ui.add_space(2.0);
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.label(RichText::new("From").color(muted()).size(12.5));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.quiet_start_draft)
                                .desired_width(60.0)
                                .hint_text("23:00"),
                        );
                        ui.label(RichText::new("To").color(muted()).size(12.5));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.quiet_end_draft)
                                .desired_width(60.0)
                                .hint_text("07:00"),
                        );
                        if outlined_button(ui, "Apply").clicked() {
                            match (
                                parse_minute_hhmm(&self.quiet_start_draft),
                                parse_minute_hhmm(&self.quiet_end_draft),
                            ) {
                                (Some(start), Some(end)) if start != end => {
                                    self.quiet_hours.start_minute = start;
                                    self.quiet_hours.end_minute = end;
                                    self.quiet_start_draft = format_minute_hhmm(start);
                                    self.quiet_end_draft = format_minute_hhmm(end);
                                    self.quiet_status = if can_save_prefs {
                                        match uplook_recorder::notify::save_quiet_hours(
                                            &self.quiet_hours,
                                        ) {
                                            Ok(()) => Some((true, "Quiet hours saved.".into())),
                                            Err(e) => Some((false, e)),
                                        }
                                    } else {
                                        Some((
                                            true,
                                            "Quiet hours applied for this session only.".into(),
                                        ))
                                    };
                                }
                                (Some(_), Some(_)) => {
                                    self.quiet_status = Some((
                                        false,
                                        "Start and end times must be different.".into(),
                                    ));
                                }
                                _ => {
                                    self.quiet_status = Some((
                                        false,
                                        "Use 24-hour HH:MM times, such as 23:00 and 07:00.".into(),
                                    ));
                                }
                            }
                        }
                    });
                    ui.add_space(4.0);
                    let mut allow_crit = self.quiet_hours.allow_critical;
                    if ui
                        .checkbox(
                            &mut allow_crit,
                            "Still allow critical outages and offline dish alerts",
                        )
                        .changed()
                    {
                        self.quiet_hours.allow_critical = allow_crit;
                        self.quiet_status = if can_save_prefs {
                            match uplook_recorder::notify::save_quiet_hours(&self.quiet_hours) {
                                Ok(()) => Some((true, "Quiet hours updated.".into())),
                                Err(e) => Some((false, e)),
                            }
                        } else {
                            Some((true, "Quiet hours updated for this session only.".into()))
                        };
                    }
                    ui.label(
                        RichText::new("Alerts are still logged in the bell and Activity.")
                            .color(muted())
                            .size(12.0),
                    );
                }
                if let Some((ok, msg)) = &self.quiet_status {
                    ui.add_space(4.0);
                    status_text(ui, if *ok { good() } else { critical() }, msg);
                }
            });

            ui.add_space(12.0);

            // Background recording
            card(ui, "Background recording", |ui| {
                if demo_mode {
                    ui.label(
                        RichText::new("Background recording is not available in demo mode.")
                            .color(muted()),
                    );
                    return;
                }
                let Some(folder) = self.folder.clone() else {
                    ui.label(
                        RichText::new("This system names no folder to keep history in.")
                            .color(muted()),
                    );
                    return;
                };
                if !autostart::SUPPORTED {
                    ui.label(
                        RichText::new("Recording in the background is not set up for this system yet.")
                            .color(muted()),
                    );
                    return;
                }
                let sys_disabled = autostart::disabled_in_system_settings(&folder);
                let mut on = !autostart::is_off(&folder);
                let setup_done = uplook_recorder::migrate::is_setup_complete(&folder);
                ui.add_enabled_ui(setup_done, |ui| {
                    if ui
                        .checkbox(
                            &mut on,
                            "Record while the app is closed, starting when you log in",
                        )
                        .changed()
                    {
                    if on {
                        self.recorder_problem = autostart::turn_on(&folder).err();
                        self.checked_ms = None;
                    } else {
                        self.ask_recording_off();
                    }
                    }
                });
                if !setup_done {
                    ui.add_space(4.0);
                    status_text(
                        ui,
                        amber(),
                        "Finish setup (Import or Start fresh) before turning on background recording.",
                    );
                }
                if sys_disabled {
                    ui.add_space(4.0);
                    status_text(
                        ui,
                        amber(),
                        "Turned off in System Settings (General → Login Items). Turn it back on there to resume.",
                    );
                    #[cfg(all(target_os = "macos", feature = "app-store"))]
                    {
                        ui.add_space(4.0);
                        if outlined_button(ui, "Open Login Items").clicked() {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(
                                "x-apple.systempreferences:com.apple.LoginItems-Settings.extension",
                            ));
                        }
                    }
                }
                if let Some(problem) = &self.recorder_problem
                    && !sys_disabled
                {
                    ui.label(RichText::new(problem).color(critical()).size(12.5));
                }
                let read = self
                    .report
                    .last_read_ms
                    .map_or("Nothing saved yet".into(), |at| {
                        format!("Last saved {}", time_since(at))
                    });
                let (color, text) = match (&self.report.problem, self.running) {
                    _ if !on => (muted(), format!("Off  ·  {read}")),
                    _ if login_expired => (amber(), format!("Waiting for you to sign in  ·  {read}")),
                    (Some(problem), _) => (amber(), format!("{problem}  ·  {read}")),
                    (None, true) => (good(), format!("Recording  ·  {read}")),
                    (None, false) => (amber(), format!("Not running  ·  {read}")),
                };
                ui.add_space(4.0);
                status_text(ui, color, &text);
            });

            #[cfg(all(target_os = "macos", not(feature = "app-store")))]
            if !demo_mode {
                if let Some(rx) = &self.prepare_move_rx
                    && let Ok(res) = rx.try_recv()
                {
                    self.prepare_move_rx = None;
                    self.checked_ms = None;
                    self.prepare_move_status = Some(match res {
                        Ok(()) => (
                            true,
                            "Ready to move. Background recording is stopped and its login item is removed. \
                             Open the Mac App Store version of Uplook to import your data, then sign in again."
                                .into(),
                        ),
                        Err(err) => (false, err),
                    });
                }
                ui.add_space(12.0);
                card(ui, "Move to Mac App Store version", |ui| {
                    ui.label(
                        RichText::new(
                            "Turns off background recording, removes its login item, and confirms the \
                             recorder has stopped so the Mac App Store version can safely copy your data. \
                             This folder and your saved login are not changed.",
                        )
                        .color(muted())
                        .size(12.5),
                    );
                    if let Some(folder) = self.folder.clone() {
                        let paused_now = paused_by_rules(&folder, None, None);
                        if !paused_now.is_empty() {
                            ui.add_space(4.0);
                            status_text(
                                ui,
                                amber(),
                                &format!(
                                    "{} device(s) are currently paused by rules. Release them first if you want them online during the move.",
                                    paused_now.len()
                                ),
                            );
                        }
                        ui.add_space(8.0);
                        let busy = self.prepare_move_rx.is_some();
                        ui.horizontal(|ui| {
                            if busy {
                                ui.spinner();
                                ui.label(
                                    RichText::new("Stopping background recorder…")
                                        .color(muted())
                                        .size(12.5),
                                );
                            } else if outlined_button(ui, "Prepare to move").clicked() {
                                let (tx, rx) = channel();
                                self.prepare_move_rx = Some(rx);
                                self.prepare_move_status = None;
                                let ctx = ui.ctx().clone();
                                std::thread::spawn(move || {
                                    let res = uplook_recorder::migrate::prepare_to_move(&folder);
                                    let _ = tx.send(res);
                                    ctx.request_repaint();
                                });
                            }
                        });
                    }
                    if let Some((ok, msg)) = &self.prepare_move_status {
                        ui.add_space(6.0);
                        status_text(ui, if *ok { good() } else { critical() }, msg);
                    }
                });
            }

            ui.add_space(12.0);

            // Export history
            card(ui, "Export history", |ui| {
                ui.label(
                    RichText::new(
                        "Export recorded dish history from this device as CSV or JSON. Logins, account details, IP addresses, MAC addresses, and dish location are never included.",
                    )
                    .color(muted())
                    .size(12.0),
                );
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    egui::ComboBox::from_id_salt("export_dataset")
                        .selected_text(
                            ExportDataset::ALL
                                .iter()
                                .find(|(d, _)| *d == self.export_dataset)
                                .map_or("Daily summary", |(_, lbl)| *lbl),
                        )
                        .show_ui(ui, |ui| {
                            for (ds, lbl) in ExportDataset::ALL {
                                ui.selectable_value(&mut self.export_dataset, ds, lbl);
                            }
                        });
                    let force_json = self.export_dataset == ExportDataset::AllJson;
                    if force_json {
                        self.export_format = ExportFormat::Json;
                    }
                    ui.add_enabled_ui(!force_json, |ui| {
                        segmented_control(ui, &mut self.export_format, &ExportFormat::ALL);
                    });
                });
                ui.add_space(8.0);
                let can_export = dish_id.is_some() && history_folder.is_some() && !self.export_busy;
                let save_label = if cfg!(target_os = "macos") {
                    "Save to file…"
                } else {
                    "Save to Downloads"
                };
                ui.add_enabled_ui(can_export, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        if outlined_button(ui, "Copy").clicked()
                            && let (Some(did), Some(folder)) = (dish_id, history_folder)
                        {
                            let did = did.to_owned();
                            let dname = dish_name.unwrap_or("Dish").to_owned();
                            let folder = folder.to_path_buf();
                            let dataset = self.export_dataset;
                            let format = self.export_format;
                            let (tx, rx) = channel();
                            let ctx = ui.ctx().clone();
                            self.export_rx = Some(rx);
                            self.export_busy = true;
                            self.export_status = None;
                            std::thread::spawn(move || {
                                let msg =
                                    match build_export(&folder, &did, &dname, dataset, format) {
                                        Ok((_, content, count)) => {
                                            ExportMsg::Copied { content, count }
                                        }
                                        Err(message) => ExportMsg::Status { ok: false, message },
                                    };
                                let _ = tx.send(msg);
                                ctx.request_repaint();
                            });
                        }
                        if primary_button(ui, save_label).clicked()
                            && let (Some(did), Some(folder)) = (dish_id, history_folder)
                        {
                            #[cfg(target_os = "macos")]
                            let dest = {
                                let suggested = suggested_filename(
                                    dish_name.unwrap_or("Dish"),
                                    self.export_dataset,
                                    self.export_format,
                                );
                                match pick_save_path(&suggested) {
                                    Ok(Some(path)) => Some(path),
                                    Ok(None) => None,
                                    Err(message) => {
                                        self.export_status = Some((false, message));
                                        None
                                    }
                                }
                            };
                            #[cfg(target_os = "macos")]
                            let should_spawn = dest.is_some();
                            #[cfg(not(target_os = "macos"))]
                            let should_spawn = true;

                            if should_spawn {
                                let did = did.to_owned();
                                let dname = dish_name.unwrap_or("Dish").to_owned();
                                let folder = folder.to_path_buf();
                                let dataset = self.export_dataset;
                                let format = self.export_format;
                                let (tx, rx) = channel();
                                let ctx = ui.ctx().clone();
                                self.export_rx = Some(rx);
                                self.export_busy = true;
                                self.export_status = None;
                                std::thread::spawn(move || {
                                    let msg = match build_export(
                                        &folder, &did, &dname, dataset, format,
                                    ) {
                                        Ok((name, content, count)) => {
                                            #[cfg(target_os = "macos")]
                                            let res = {
                                                let path = dest.expect("checked above");
                                                write_export_to_path(&path, &content)
                                                    .map(|()| Some(path))
                                            };
                                            #[cfg(not(target_os = "macos"))]
                                            let res = save_export(&name, &content);
                                            let _ = name;
                                            match res {
                                                Ok(Some(path)) => ExportMsg::Status {
                                                    ok: true,
                                                    message: format!(
                                                        "Saved {count} row(s) to {}.",
                                                        path.display()
                                                    ),
                                                },
                                                Ok(None) => ExportMsg::Status {
                                                    ok: true,
                                                    message: String::new(),
                                                },
                                                Err(message) => {
                                                    ExportMsg::Status { ok: false, message }
                                                }
                                            }
                                        }
                                        Err(message) => ExportMsg::Status { ok: false, message },
                                    };
                                    let _ = tx.send(msg);
                                    ctx.request_repaint();
                                });
                            }
                        }
                        if self.export_busy {
                            ui.spinner();
                            ui.label(RichText::new("Exporting…").color(muted()).size(12.0));
                        }
                        if outlined_button(ui, "Monthly health report").clicked()
                            && let (Some(did), Some(folder)) = (dish_id, history_folder)
                        {
                            self.health_report.open(
                                folder.to_path_buf(),
                                did.to_owned(),
                                dish_name.unwrap_or("Starlink Dish").to_owned(),
                            );
                        }
                    });
                });
                if dish_id.is_none() || history_folder.is_none() {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Sign in or enter demo mode to export dish history.")
                            .color(muted())
                            .size(12.0),
                    );
                }
                if let Some((ok, msg)) = &self.export_status
                    && !msg.is_empty()
                {
                    ui.add_space(6.0);
                    status_text(ui, if *ok { good() } else { critical() }, msg);
                }
            });

            ui.add_space(12.0);

            // Backup & restore (local, never includes Starlink login)
            if let Some(rx) = &self.backup_rx {
                match rx.try_recv() {
                    Ok(Ok((msg, did_restore))) => {
                        self.backup_rx = None;
                        self.backup_busy = false;
                        self.backup_status = Some((true, msg));
                        if did_restore {
                            if let Some(folder) = &self.folder {
                                let loaded = crate::look::load_theme_mode(folder);
                                *theme_mode = loaded;
                                crate::look::sync_theme(ui.ctx(), *theme_mode);
                            }
                            let qh = uplook_recorder::notify::load_quiet_hours();
                            self.quiet_start_draft = format_minute_hhmm(qh.start_minute);
                            self.quiet_end_draft = format_minute_hhmm(qh.end_minute);
                            self.quiet_hours = qh;
                            self.checked_ms = None;
                        }
                    }
                    Ok(Err(err)) => {
                        self.backup_rx = None;
                        self.backup_busy = false;
                        self.backup_status = Some((false, err));
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.backup_rx = None;
                        self.backup_busy = false;
                    }
                }
            }
            if let Some(rx) = &self.inspect_rx {
                match rx.try_recv() {
                    Ok(Ok(preview)) => {
                        self.inspect_rx = None;
                        self.backup_busy = false;
                        self.restore_include_history = preview.has_history;
                        self.restore_preview = Some(preview);
                        self.backup_status = None;
                        #[cfg(not(target_os = "macos"))]
                        {
                            self.restore_picker_open = false;
                        }
                    }
                    Ok(Err(err)) => {
                        self.inspect_rx = None;
                        self.backup_busy = false;
                        self.backup_status = Some((false, err));
                        #[cfg(not(target_os = "macos"))]
                        {
                            self.restore_picker_open = false;
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.inspect_rx = None;
                        self.backup_busy = false;
                        self.backup_status =
                            Some((false, "Could not inspect backup folder.".into()));
                    }
                }
            }
            #[cfg(not(target_os = "macos"))]
            if let Some(rx) = &self.restore_downloads_rx {
                match rx.try_recv() {
                    Ok(found) => {
                        self.restore_downloads = found;
                        self.restore_downloads_rx = None;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.restore_downloads_rx = None;
                    }
                }
            }
            card(ui, "Backup & restore", |ui| {
                ui.label(
                    RichText::new(
                        "Save or restore your rules, device names, preferences, and optional \
                         history database in a local folder. Your Starlink login and lock files \
                         are never copied.",
                    )
                    .color(muted())
                    .size(12.5),
                );
                ui.add_space(8.0);
                let backup_enabled = !demo_mode && self.folder.is_some() && !self.backup_busy;
                ui.add_enabled_ui(backup_enabled, |ui| {
                    ui.checkbox(
                        &mut self.backup_include_history,
                        "Include recorded history database",
                    );
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if primary_button(ui, "Create backup…").clicked()
                            && let Some(src_folder) = self.folder.clone()
                        {
                            #[cfg(target_os = "macos")]
                            let dest_parent = pick_backup_folder(
                                "Choose where to save your Uplook backup",
                                "Back up here",
                            );
                            #[cfg(not(target_os = "macos"))]
                            let dest_parent = default_downloads_dir();
                            if let Some(dest) = dest_parent {
                                let include_history = self.backup_include_history;
                                let (tx, rx) = channel();
                                self.backup_rx = Some(rx);
                                self.backup_busy = true;
                                self.backup_status = None;
                                let ctx = ui.ctx().clone();
                                std::thread::spawn(move || {
                                    let res = uplook_recorder::backup::create_backup(
                                        &src_folder,
                                        &dest,
                                        include_history,
                                        env!("CARGO_PKG_VERSION"),
                                    )
                                    .map(|report| {
                                        let extra = if report.included_history {
                                            " and history database"
                                        } else {
                                            ""
                                        };
                                        (
                                            format!(
                                                "Backup saved ({} settings files{extra}): {}",
                                                report.files.len(),
                                                report.folder.display()
                                            ),
                                            false,
                                        )
                                    });
                                    let _ = tx.send(res);
                                    ctx.request_repaint();
                                });
                            }
                        }
                        if outlined_button(ui, "Restore backup…").clicked() {
                            #[cfg(target_os = "macos")]
                            {
                                if let Some(chosen) = pick_backup_folder(
                                    "Choose an Uplook backup folder",
                                    "Inspect",
                                ) {
                                    self.start_inspect_backup(ui.ctx(), chosen);
                                }
                            }
                            #[cfg(not(target_os = "macos"))]
                            {
                                self.restore_picker_open = true;
                                self.backup_status = None;
                                self.start_downloads_scan(ui.ctx());
                            }
                        }
                        if self.backup_busy {
                            ui.spinner();
                            ui.label(RichText::new("Working…").color(muted()).size(12.0));
                        }
                    });
                });
                if demo_mode {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Backups are disabled in demo mode.")
                            .color(muted())
                            .size(12.0),
                    );
                } else if self.running {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Turn off background recording before restoring a backup.",
                        )
                        .color(muted())
                        .size(12.0),
                    );
                }
                if let Some((ok, msg)) = &self.backup_status
                    && !msg.is_empty()
                {
                    ui.add_space(6.0);
                    status_text(ui, if *ok { good() } else { critical() }, msg);
                }
            });

            ui.add_space(12.0);

            // Appearance
            card(ui, "Appearance", |ui| {
                const MODES: [(ThemeMode, &str); 3] = [
                    (ThemeMode::Dark, "Dark"),
                    (ThemeMode::Light, "Light"),
                    (ThemeMode::System, "System"),
                ];
                let before = *theme_mode;
                segmented_control(ui, theme_mode, &MODES);
                if *theme_mode != before {
                    crate::look::sync_theme(ui.ctx(), *theme_mode);
                    if can_save_prefs
                        && let Some(folder) = &self.folder
                    {
                        let _ = save_theme_mode(folder, *theme_mode);
                    }
                }
                ui.add_space(4.0);
                ui.label(
                    RichText::new("System follows your operating system's appearance setting.")
                        .color(muted())
                        .size(12.0),
                );
            });

            ui.add_space(12.0);

            // About
            card(ui, "About", |ui| {
                fact(ui, "App", concat!("Uplook ", env!("CARGO_PKG_VERSION")), text());
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "Unofficial desktop monitor for Starlink. Not affiliated with SpaceX or Starlink.",
                    )
                    .color(muted())
                    .size(12.5),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "Only your Starlink login is encrypted on this device. History, rules, \
                         device names, and settings are stored unencrypted inside Uplook's \
                         private app folder.",
                    )
                    .color(muted())
                    .size(12.0),
                );
                ui.add_space(6.0);
                ui.hyperlink_to(
                    RichText::new("Privacy Policy (etherealpulse.net/uplook/privacy)").size(12.5),
                    "https://etherealpulse.net/uplook/privacy",
                );
                ui.add_space(6.0);
                egui::CollapsingHeader::new(
                    RichText::new("Keyboard shortcuts")
                        .color(text())
                        .size(12.5),
                )
                .id_salt("settings_keyboard_shortcuts")
                .default_open(false)
                .show(ui, |ui| {
                    let m = if cfg!(target_os = "macos") {
                        "⌘"
                    } else {
                        "Ctrl"
                    };
                    egui::Grid::new("settings_shortcuts_grid")
                        .num_columns(2)
                        .spacing([18.0, 4.0])
                        .show(ui, |ui| {
                            for (keys, desc) in [
                                (format!("{m}+1"), "Home"),
                                (format!("{m}+2"), "Activity"),
                                (format!("{m}+3"), "Network"),
                                (format!("{m}+4"), "Settings"),
                                (format!("{m}+5"), "Dish details"),
                                (format!("{m}+["), "Close open panel or subview"),
                                (format!("{m}+]"), "Switch to next dish"),
                                (format!("{m}+K"), "Jump to Network & filter devices"),
                                ("/".to_owned(), "Filter devices (when on Network list)"),
                            ] {
                                ui.label(
                                    RichText::new(keys)
                                        .color(text())
                                        .monospace()
                                        .size(11.5),
                                );
                                ui.label(RichText::new(desc).color(muted()).size(12.0));
                                ui.end_row();
                            }
                        });
                });
            });
        });

        self.health_report.show(ui.ctx());

        #[cfg(not(target_os = "macos"))]
        if self.restore_picker_open {
            let mut close = false;
            let mut inspect_target: Option<PathBuf> = None;
            let mut refresh_list = false;
            let found = &self.restore_downloads;
            let scanning = self.restore_downloads_rx.is_some();
            let inspecting = self.inspect_rx.is_some();
            let modal = egui::Modal::new(egui::Id::unique("restore_picker_modal"))
                .frame(
                    egui::Frame::new()
                        .fill(surface())
                        .stroke(Stroke::new(1.0, outline().gamma_multiply(0.7)))
                        .corner_radius(CornerRadius::same(18))
                        .inner_margin(Margin::same(20)),
                )
                .show(ui.ctx(), |ui| {
                    ui.set_width(440.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Choose a backup folder")
                                .size(18.0)
                                .strong()
                                .color(text()),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !scanning && text_button(ui, "Refresh").clicked() {
                                refresh_list = true;
                            }
                        });
                    });
                    ui.add_space(8.0);
                    if scanning {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new("Looking in Downloads…")
                                    .color(muted())
                                    .size(12.0),
                            );
                        });
                        ui.add_space(8.0);
                    } else if !found.is_empty() {
                        ui.label(
                            RichText::new("Found in Downloads:")
                                .color(muted())
                                .size(12.0),
                        );
                        ui.add_space(4.0);
                        for path in found.iter().take(6) {
                            let label = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.display().to_string());
                            if ui
                                .add_enabled(!inspecting, egui::Button::new(&label))
                                .clicked()
                            {
                                inspect_target = Some(path.clone());
                            }
                        }
                        ui.add_space(8.0);
                    }
                    ui.label(
                        RichText::new("Or paste the full path to a backup folder:")
                            .color(muted())
                            .size(12.0),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.restore_path_draft)
                            .desired_width(f32::INFINITY)
                            .hint_text("/path/to/uplook-backup-…"),
                    );
                    if inspecting {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new("Checking backup…").color(muted()).size(12.0));
                        });
                    }
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let trimmed = self.restore_path_draft.trim();
                            if ui
                                .add_enabled(
                                    !trimmed.is_empty() && !inspecting,
                                    egui::Button::new("Inspect"),
                                )
                                .clicked()
                            {
                                inspect_target = Some(PathBuf::from(trimmed));
                            }
                            if outlined_button(ui, "Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
                });
            if refresh_list {
                self.start_downloads_scan(ui.ctx());
            }
            if let Some(target) = inspect_target {
                self.start_inspect_backup(ui.ctx(), target);
            }
            if close || modal.should_close() {
                self.restore_picker_open = false;
            }
        }

        if let Some(preview) = self.restore_preview.clone() {
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("confirm_restore_backup"))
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
                        RichText::new("Restore Uplook backup?")
                            .size(18.0)
                            .strong()
                            .color(text()),
                    );
                    ui.add_space(8.0);
                    fact(ui, "Created", &preview.created_at, text());
                    fact(ui, "App version", &preview.app_version, text());
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Settings files to restore:")
                            .color(muted())
                            .size(12.0),
                    );
                    let list = if preview.files.is_empty() {
                        "None".to_owned()
                    } else {
                        preview.files.join(", ")
                    };
                    ui.label(RichText::new(list).color(text()).size(12.0));
                    if preview.has_history {
                        ui.add_space(6.0);
                        ui.checkbox(
                            &mut self.restore_include_history,
                            "Also restore history database (replaces current history)",
                        );
                    }
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(
                            "Your Starlink login is not in this backup and will not be changed.",
                        )
                        .color(muted())
                        .size(12.0),
                    );
                    if self.running {
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(
                                "Background recording is running. Turn it off before restoring.",
                            )
                            .color(critical())
                            .size(12.5),
                        );
                    }
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            let can_restore = !self.running && self.folder.is_some();
                            if ui
                                .add_enabled(
                                    can_restore,
                                    egui::Button::new(
                                        RichText::new("Restore")
                                            .size(12.5)
                                            .strong()
                                            .color(crate::look::on_amber()),
                                    )
                                    .fill(amber())
                                    .stroke(Stroke::NONE)
                                    .corner_radius(CornerRadius::same(99)),
                                )
                                .clicked()
                                && let Some(dst) = self.folder.clone()
                            {
                                let include_history =
                                    preview.has_history && self.restore_include_history;
                                self.backup_busy = true;
                                self.backup_status = None;
                                action = SettingsAction::BeginRestore {
                                    backup_dir: preview.folder.clone(),
                                    dst_folder: dst,
                                    include_history,
                                };
                                close = true;
                            }
                            if outlined_button(ui, "Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
                });
            if close || modal.should_close() {
                self.restore_preview = None;
            }
        }

        if self.release_step(ui, account) {
            action = SettingsAction::SignOutConfirmed;
        }

        if self.confirm_signout {
            let mut close = false;
            let paused_now = self
                .folder
                .as_deref()
                .map(|f| paused_by_rules(f, None, None))
                .unwrap_or_default();
            let modal = egui::Modal::new(egui::Id::unique("confirm_signout"))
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
                        RichText::new("Sign out of Starlink?")
                            .size(18.0)
                            .strong()
                            .color(text()),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(
                            "Signing out stops background recording and removes your saved login \
                             from this computer. Your recorded history stays on disk.",
                        )
                        .color(text())
                        .size(13.0),
                    );
                    if !paused_now.is_empty() {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("These devices are currently paused by rules:")
                                .color(amber())
                                .size(12.5)
                                .strong(),
                        );
                        for dev in &paused_now {
                            ui.label(
                                RichText::new(format!("• {}", dev.label))
                                    .color(amber())
                                    .size(12.5),
                            );
                        }
                    }
                    if let Some(err) = &self.release_error {
                        ui.add_space(8.0);
                        ui.label(RichText::new(err).color(critical()).size(12.5));
                    }
                    ui.add_space(16.0);
                    let releasing = self.release_rx.is_some();
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            if releasing {
                                ui.spinner();
                                ui.label(RichText::new("Releasing…").color(muted()).size(12.5));
                            } else {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Sign out")
                                                .size(12.5)
                                                .strong()
                                                .color(crate::look::on_amber()),
                                        )
                                        .fill(critical())
                                        .stroke(Stroke::NONE)
                                        .corner_radius(CornerRadius::same(99)),
                                    )
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    if !paused_now.is_empty()
                                        && let Some(folder) = &self.folder
                                    {
                                        let _ = uplook_recorder::rules::hand_over_rule_paused_to_by_hand(
                                            folder,
                                        );
                                    }
                                    action = SettingsAction::SignOutConfirmed;
                                    close = true;
                                }
                                if !paused_now.is_empty()
                                    && outlined_button(ui, "Release first").clicked()
                                    && let (Some(feed), Some(folder)) = (account, &self.folder)
                                {
                                    self.release_intent = Some(ReleaseIntent::SignOut);
                                    self.paused_devices = paused_now.clone();
                                    let (tx, rx) = channel();
                                    self.release_rx = Some(rx);
                                    feed.release_rule_devices(folder.clone(), paused_now, tx);
                                }
                                if outlined_button(ui, "Cancel").clicked() {
                                    close = true;
                                }
                            }
                        });
                    });
                });
            if close || (self.release_rx.is_none() && modal.should_close()) {
                self.confirm_signout = false;
                self.release_error = None;
                if self.release_rx.is_none() {
                    self.release_intent = None;
                    self.paused_devices.clear();
                }
            }
        }

        action
    }

    /// Turn recording off, or first ask about the devices that rules have paused.
    pub fn ask_recording_off(&mut self) {
        let Some(folder) = self.folder.clone() else {
            return;
        };
        let paused_now = paused_by_rules(&folder, None, None);
        if paused_now.is_empty() {
            self.recorder_problem = autostart::turn_off(&folder).err();
            self.checked_ms = None;
        } else {
            self.release_intent = Some(ReleaseIntent::TurnOffRecording);
            self.paused_devices = paused_now;
            self.release_error = None;
        }
    }

    pub fn recorder_problem(&self) -> Option<&str> {
        self.recorder_problem.as_deref()
    }

    fn start_inspect_backup(&mut self, ctx: &egui::Context, chosen: PathBuf) {
        let (tx, rx) = channel();
        self.inspect_rx = Some(rx);
        self.backup_busy = true;
        self.backup_status = None;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(uplook_recorder::backup::inspect_backup(&chosen));
            ctx.request_repaint();
        });
    }

    #[cfg(not(target_os = "macos"))]
    fn start_downloads_scan(&mut self, ctx: &egui::Context) {
        let (tx, rx) = channel();
        self.restore_downloads_rx = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(list_downloads_backups());
            ctx.request_repaint();
        });
    }

    pub fn finish_restore(&mut self, result: Result<String, String>) {
        self.backup_busy = false;
        match result {
            Ok(msg) => {
                self.backup_status = Some((true, msg));
                let qh = uplook_recorder::notify::load_quiet_hours();
                self.quiet_start_draft = format_minute_hhmm(qh.start_minute);
                self.quiet_end_draft = format_minute_hhmm(qh.end_minute);
                self.quiet_hours = qh;
                self.checked_ms = None;
            }
            Err(err) => {
                self.backup_status = Some((false, err));
            }
        }
    }

    /// Polls any in-flight rule-device release started from Settings. Returns true to sign out.
    pub fn poll_release(&mut self) -> bool {
        if let Some(rx) = &self.release_rx
            && let Ok(res) = rx.try_recv()
        {
            self.release_rx = None;
            if res.still_paused.is_empty() {
                match self.release_intent.take() {
                    Some(ReleaseIntent::SignOut) => {
                        self.confirm_signout = false;
                        self.paused_devices.clear();
                        self.release_error = None;
                        return true;
                    }
                    Some(ReleaseIntent::TurnOffRecording) => {
                        if let Some(folder) = &self.folder {
                            self.recorder_problem = autostart::turn_off(folder).err();
                        }
                        self.paused_devices.clear();
                        self.release_error = None;
                        self.checked_ms = None;
                    }
                    None => {}
                }
            } else {
                let list: Vec<String> = res
                    .still_paused
                    .iter()
                    .map(|(n, why)| format!("{n} ({why})"))
                    .collect();
                self.release_error = Some(format!("Still paused: {}.", list.join(", ")));
            }
        }
        false
    }

    /// The question about paused devices, and what follows the answer. True to sign out.
    pub fn release_step(&mut self, ui: &egui::Ui, account: Option<&AccountFeed>) -> bool {
        let mut sign_out = self.poll_release();

        if let Some(intent) = self.release_intent
            && !self.paused_devices.is_empty()
            && !self.confirm_signout
        {
            let mut close = false;
            let title = match intent {
                ReleaseIntent::SignOut => "Release paused devices before signing out?",
                ReleaseIntent::TurnOffRecording => {
                    "Release paused devices before turning off recording?"
                }
            };
            egui::Modal::new(egui::Id::unique("confirm_release_before_settings"))
                .frame(
                    egui::Frame::new()
                        .fill(surface())
                        .stroke(Stroke::new(1.0, outline().gamma_multiply(0.7)))
                        .corner_radius(CornerRadius::same(18))
                        .inner_margin(Margin::same(20)),
                )
                .show(ui.ctx(), |ui| {
                    ui.set_width(420.0);
                    ui.label(RichText::new(title).size(17.0).strong().color(text()));
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("These devices are currently paused by rules:")
                            .color(text())
                            .size(13.0),
                    );
                    for dev in &self.paused_devices {
                        ui.label(
                            RichText::new(format!("• {}", dev.label))
                                .color(amber())
                                .size(13.0),
                        );
                    }
                    if let Some(err) = &self.release_error {
                        ui.add_space(8.0);
                        ui.label(RichText::new(err).color(critical()).size(12.5));
                    }
                    ui.add_space(14.0);
                    let releasing = self.release_rx.is_some();
                    ui.horizontal(|ui| {
                        if releasing {
                            ui.spinner();
                            ui.label(RichText::new("Releasing…").color(muted()).size(12.5));
                        } else {
                            if outlined_button(ui, "Release and continue").clicked()
                                && let (Some(feed), Some(folder)) = (account, &self.folder)
                            {
                                let (tx, rx) = channel();
                                self.release_rx = Some(rx);
                                feed.release_rule_devices(
                                    folder.clone(),
                                    self.paused_devices.clone(),
                                    tx,
                                );
                            }
                            if outlined_button(ui, "Keep paused").clicked() {
                                if let Some(folder) = &self.folder {
                                    let _ =
                                        uplook_recorder::rules::hand_over_rule_paused_to_by_hand(
                                            folder,
                                        );
                                }
                                match intent {
                                    ReleaseIntent::SignOut => {
                                        sign_out = true;
                                    }
                                    ReleaseIntent::TurnOffRecording => {
                                        if let Some(folder) = &self.folder {
                                            self.recorder_problem =
                                                autostart::turn_off(folder).err();
                                        }
                                        self.checked_ms = None;
                                    }
                                }
                                close = true;
                            }
                            if text_button(ui, "Cancel").clicked() {
                                close = true;
                            }
                        }
                    });
                });
            if close {
                self.release_intent = None;
                self.paused_devices.clear();
                self.release_error = None;
            }
        }
        sign_out
    }
}
