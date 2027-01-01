//! First-run App Store setup screen: Import existing Uplook data from a folder the user
//! chooses via `NSOpenPanel`, or Start fresh. Never runs automatically, and the App Store
//! version does not record or run rules until one of these choices succeeds.

use crate::look::{
    amber, card, critical, good, muted, outline, outlined_button, primary_button, status_text,
    surface, text, text_button,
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
    importing: Option<std::sync::mpsc::Receiver<Result<ImportReport, String>>>,
    status_ok: Option<String>,
    status_err: Option<String>,
    last_report: Option<ImportReport>,
}

#[cfg(all(target_os = "macos", feature = "app-store"))]
fn real_home_dir() -> Option<PathBuf> {
    use std::ffi::CStr;
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0 as libc::c_char; 4096];
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let uid = unsafe { libc::getuid() };
    loop {
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                pwd.as_mut_ptr(),
                buf.as_mut_ptr(),
                buf.len(),
                &mut result,
            )
        };
        if rc == libc::ERANGE && buf.len() < 65_536 {
            buf.resize((buf.len() * 2).min(65_536), 0);
            continue;
        }
        if rc != 0 || result.is_null() {
            return None;
        }
        let pwd = unsafe { pwd.assume_init() };
        if pwd.pw_dir.is_null() {
            return None;
        }
        let raw = unsafe { CStr::from_ptr(pwd.pw_dir) }.to_bytes();
        if raw.is_empty() {
            return None;
        }
        return Some(PathBuf::from(std::ffi::OsStr::from_bytes(raw)));
    }
}

#[cfg(all(target_os = "macos", feature = "app-store"))]
fn pick_folder() -> Option<PathBuf> {
    use objc2::rc::Retained;
    use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{MainThreadMarker, NSString, NSURL};

    let mtm = MainThreadMarker::new()?;
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(false);
    panel.setCanChooseDirectories(true);
    panel.setAllowsMultipleSelection(false);
    let title = NSString::from_str("Choose your existing Uplook data folder");
    panel.setTitle(Some(&title));
    let prompt = NSString::from_str("Import");
    panel.setPrompt(Some(&prompt));
    // Inside the sandbox, HOME points to the container and is_dir() fails before the user
    // picks the folder. Point the picker at the real home directory directly.
    if let Some(home) = real_home_dir() {
        let default = home.join("Library/Application Support/uplook");
        if let Some(path_str) = default.to_str() {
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

        if let Some(rx) = &self.importing {
            match rx.try_recv() {
                Ok(Ok(report)) => {
                    self.importing = None;
                    self.status_err = None;
                    self.status_ok = Some(format!(
                        "Imported {} file(s). Your old folder was not changed. Sign in again to reconnect your Starlink account.",
                        report.imported_files.len()
                    ));
                    self.last_report = Some(report);
                }
                Ok(Err(err)) => {
                    self.importing = None;
                    self.status_ok = None;
                    self.status_err = Some(err);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.importing = None;
                    self.status_ok = None;
                    self.status_err = Some("The import stopped unexpectedly.".into());
                }
            }
        }

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_space(28.0);
                ui.vertical_centered(|ui| {
                    ui.set_max_width(580.0);
                    ui.label(
                        RichText::new("Welcome to Uplook")
                            .size(26.0)
                            .strong()
                            .color(text()),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "Before Uplook records in the background or runs any rules, choose \
                             whether to move data from an existing Uplook installation or start fresh.",
                        )
                        .color(muted())
                        .size(13.5),
                    );
                    ui.add_space(18.0);

                    card(ui, "Move existing Uplook data", |ui| {
                        ui.label(
                            RichText::new(
                                "1. In the old Uplook app, open Settings and click \"Prepare to move\" \
                                 so its background recorder stops.\n\
                                 2. Click \"Choose folder & import…\". If the folder isn't visible because \
                                 Library is hidden in Finder, press Command-Shift-G (⌘⇧G) and paste:\n\
                                 ~/Library/Application Support/uplook\n\
                                 3. Uplook copies and checks history, rules, device names, alert settings, \
                                 and saved dish/router settings. Your old folder is never changed, and \
                                 lock files are skipped.",
                            )
                            .color(text())
                            .size(13.0),
                        );
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(
                                "Your saved Starlink login cannot be moved into the App Store version. \
                                 You will need to sign in again.",
                            )
                            .color(amber())
                            .size(12.5),
                        );
                        ui.add_space(12.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            if self.importing.is_some() {
                                ui.spinner();
                                ui.label(
                                    RichText::new("Importing and checking your files…")
                                        .color(muted())
                                        .size(12.5),
                                );
                            } else if primary_button(ui, "Choose folder & import…").clicked()
                                && let (Some(src), Some(dst_dir)) = (pick_folder(), dst.clone())
                            {
                                let (tx, rx) = std::sync::mpsc::channel();
                                let ctx = ui.ctx().clone();
                                self.importing = Some(rx);
                                self.status_ok = None;
                                self.status_err = None;
                                std::thread::spawn(move || {
                                    let _ = tx.send(migrate::import_from_folder(&src, &dst_dir));
                                    ctx.request_repaint();
                                });
                            }
                            if outlined_button(ui, "Copy folder path").clicked() {
                                ui.ctx()
                                    .copy_text("~/Library/Application Support/uplook".into());
                            }
                        });
                        if let Some(err) = &self.status_err {
                            ui.add_space(8.0);
                            status_text(ui, critical(), err);
                        }
                        if let Some(ok) = &self.status_ok {
                            ui.add_space(8.0);
                            status_text(ui, good(), ok);
                            if let Some(report) = &self.last_report {
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(format!(
                                        "Moved: {}",
                                        report.imported_files.join(", ")
                                    ))
                                    .color(muted())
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
                            .color(muted())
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
                        .color(muted())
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
                        .fill(surface())
                        .stroke(Stroke::new(1.0, outline().gamma_multiply(0.7)))
                        .corner_radius(CornerRadius::same(18))
                        .inner_margin(Margin::same(20)),
                )
                .show(ui.ctx(), |ui| {
                    ui.set_width(420.0);
                    ui.label(
                        RichText::new("Start fresh?")
                            .size(18.0)
                            .strong()
                            .color(text()),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(
                            "If you used an older version of Uplook, turn off background recording \
                             in the old version first so two recorders never run against the same \
                             Starlink kit.",
                        )
                        .color(amber())
                        .size(13.0),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("You will need to sign in to your Starlink account again.")
                            .color(text())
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
