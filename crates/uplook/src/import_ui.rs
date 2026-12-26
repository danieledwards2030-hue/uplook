//! First-run App Store setup screen: Import existing Uplook data from a folder the user
//! chooses via `NSOpenPanel`, or Start fresh. Never runs automatically, and the App Store
//! version does not record or run rules until one of these choices succeeds.

use crate::look::{
    AMBER, CRITICAL, GOOD, MUTED, OUTLINE, SURFACE, TEXT, card, outlined_button, primary_button,
    status_text, text_button,
};
use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};
use std::path::PathBuf;
use uplook_recorder::migrate::{self, ImportReport};

pub enum SetupAction {
    None,
    Completed,
    EnterDemo,
}

#[derive(Default)]
pub struct ImportScreen {
    confirm_fresh: bool,
    status_ok: Option<String>,
    status_err: Option<String>,
    last_report: Option<ImportReport>,
}

#[cfg(all(target_os = "macos", feature = "app-store"))]
fn pick_folder() -> Option<PathBuf> {
    use objc2::rc::Retained;
    use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{MainThreadMarker, NSString, NSURL};

    let mtm = MainThreadMarker::new()?;
    let panel = unsafe { NSOpenPanel::openPanel(mtm) };
    panel.setCanChooseFiles(false);
    panel.setCanChooseDirectories(true);
    panel.setAllowsMultipleSelection(false);
    let title = NSString::from_str("Choose your existing Uplook data folder");
    panel.setTitle(Some(&title));
    let prompt = NSString::from_str("Import");
    panel.setPrompt(Some(&prompt));
    if let Some(home) = std::env::var_os("HOME") {
        let default = PathBuf::from(home).join("Library/Application Support/uplook");
        if default.is_dir()
            && let Some(path_str) = default.to_str()
        {
            let ns_path = NSString::from_str(path_str);
            let url: Retained<NSURL> = NSURL::fileURLWithPath_isDirectory(&ns_path, true);
            panel.setDirectoryURL(Some(&url));
        }
    }
    let response = panel.runModal();
    if response != NSModalResponseOK {
        return None;
    }
    let url = panel.URL()?;
    let path = url.path()?;
    Some(PathBuf::from(path.to_string()))
}

#[cfg(not(all(target_os = "macos", feature = "app-store")))]
#[allow(dead_code)]
fn pick_folder() -> Option<PathBuf> {
    None
}

impl ImportScreen {
    #[allow(dead_code)]
    pub fn show(&mut self, ui: &mut egui::Ui) -> SetupAction {
        let mut action = SetupAction::None;
        let dst = uplook_recorder::folder().ok();

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_space(28.0);
                ui.vertical_centered(|ui| {
                    ui.set_max_width(580.0);
                    ui.label(
                        RichText::new("Welcome to Uplook")
                            .size(26.0)
                            .strong()
                            .color(TEXT),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "Before Uplook records in the background or runs any rules, choose \
                             whether to move data from an existing Uplook installation or start fresh.",
                        )
                        .color(MUTED)
                        .size(13.5),
                    );
                    ui.add_space(18.0);

                    card(ui, "Move existing Uplook data", |ui| {
                        ui.label(
                            RichText::new(
                                "1. In the old Uplook app, open Settings and click \"Prepare to move\" \
                                 so its background recorder stops.\n\
                                 2. Choose your old data folder (usually ~/Library/Application Support/uplook).\n\
                                 3. Uplook copies and checks history, rules, device names, alert settings, \
                                 and saved dish/router settings. Your old folder is never changed, and \
                                 lock files are skipped.",
                            )
                            .color(TEXT)
                            .size(13.0),
                        );
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(
                                "Your saved Starlink login cannot be moved into the App Store version. \
                                 You will need to sign in again.",
                            )
                            .color(AMBER)
                            .size(12.5),
                        );
                        ui.add_space(12.0);
                        if primary_button(ui, "Choose folder & import…").clicked()
                            && let (Some(src), Some(dst_dir)) = (pick_folder(), dst.as_deref())
                        {
                            match migrate::import_from_folder(&src, dst_dir) {
                                Ok(report) => {
                                    self.status_err = None;
                                    self.status_ok = Some(format!(
                                        "Imported {} file(s). Your old folder was not changed. Sign in again to reconnect your Starlink account.",
                                        report.imported_files.len()
                                    ));
                                    self.last_report = Some(report);
                                }
                                Err(err) => {
                                    self.status_ok = None;
                                    self.status_err = Some(err);
                                }
                            }
                        }
                        if let Some(err) = &self.status_err {
                            ui.add_space(8.0);
                            status_text(ui, CRITICAL, err);
                        }
                        if let Some(ok) = &self.status_ok {
                            ui.add_space(8.0);
                            status_text(ui, GOOD, ok);
                            if let Some(report) = &self.last_report {
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(format!(
                                        "Moved: {}",
                                        report.imported_files.join(", ")
                                    ))
                                    .color(MUTED)
                                    .size(12.0),
                                );
                            }
                            ui.add_space(10.0);
                            if primary_button(ui, "Continue to Uplook").clicked() {
                                action = SetupAction::Completed;
                            }
                        }
                    });

                    ui.add_space(12.0);

                    card(ui, "Start fresh or explore", |ui| {
                        ui.label(
                            RichText::new(
                                "If you don't have an older Uplook installation, start with an empty \
                                 folder. You can also explore every screen offline in demo mode.",
                            )
                            .color(MUTED)
                            .size(13.0),
                        );
                        ui.add_space(10.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            if outlined_button(ui, "Start fresh").clicked() {
                                self.confirm_fresh = true;
                            }
                            if outlined_button(ui, "Try demo mode").clicked() {
                                action = SetupAction::EnterDemo;
                            }
                        });
                    });

                    ui.add_space(14.0);
                    ui.label(
                        RichText::new(
                            "Not affiliated with SpaceX or Starlink. Only your Starlink login is \
                             encrypted on this device; history, rules, and settings are stored \
                             unencrypted inside Uplook's private app folder.",
                        )
                        .color(MUTED)
                        .size(11.5),
                    );
                    ui.add_space(4.0);
                    ui.hyperlink_to(
                        RichText::new("Privacy Policy").size(11.5),
                        "https://etherealpulse.net/uplook/privacy",
                    );
                });
            });
        });

        if self.confirm_fresh {
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("confirm_start_fresh"))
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
                        RichText::new("Start fresh?")
                            .size(18.0)
                            .strong()
                            .color(TEXT),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(
                            "If you used an older version of Uplook, turn off background recording \
                             in the old version first so two recorders never run against the same \
                             Starlink kit.",
                        )
                        .color(AMBER)
                        .size(13.0),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("You will need to sign in to your Starlink account again.")
                            .color(TEXT)
                            .size(13.0),
                    );
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            if primary_button(ui, "Start fresh").clicked()
                                && let Some(dst_dir) = &dst
                            {
                                match migrate::mark_setup_fresh(dst_dir) {
                                    Ok(()) => {
                                        action = SetupAction::Completed;
                                        close = true;
                                    }
                                    Err(err) => {
                                        self.status_err = Some(err);
                                        close = true;
                                    }
                                }
                            }
                            if text_button(ui, "Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
                });
            if close || modal.should_close() {
                self.confirm_fresh = false;
            }
        }

        action
    }
}
