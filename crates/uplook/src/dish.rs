//! The dish itself: where it points, and what it says about its own state.

use crate::app::Shown;
use crate::look::{
    amber, canvas, card_header, critical, duration, fact, good, muted, outline, primary,
    status_text, text,
};
use eframe::egui::{
    self, Align2, Color32, FontId, Pos2, RichText, Sense, Shape, Stroke, epaint::PathShape,
};
use serde_json::Value;
use uplook_core::alignment::{Alignment, alignment};

pub struct DishLocationContext<'a> {
    pub dish_id: Option<&'a str>,
    pub dish_name: &'a str,
    pub h3_cell_id: Option<&'a Value>,
    pub plan: Option<&'a uplook_cloud::ServiceLine>,
    /// When the dish's own readings arrived, and whether the last try to renew them failed.
    pub read: Option<(Option<f64>, bool)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DishAction {
    None,
    OpenSettings,
    OpenSetupHelper,
}

#[derive(Default)]
pub struct EnergyBatteryPanel {
    dish_id: Option<String>,
    folder: Option<std::path::PathBuf>,
    rate_draft: String,
    currency_draft: String,
    battery_draft: String,
    saved: uplook_recorder::energy_prefs::DishEnergyPrefs,
    status: Option<(bool, String)>,
}

impl EnergyBatteryPanel {
    fn sync(&mut self, dish_id: &str, folder: &std::path::Path) {
        if self.dish_id.as_deref() == Some(dish_id) && self.folder.as_deref() == Some(folder) {
            return;
        }
        let prefs = uplook_recorder::energy_prefs::load(folder)
            .dishes
            .remove(dish_id)
            .unwrap_or_default();
        self.rate_draft = prefs
            .rate_per_kwh
            .map(|r| {
                format!("{r:.4}")
                    .trim_end_matches('0')
                    .trim_end_matches('.')
                    .to_owned()
            })
            .unwrap_or_default();
        self.currency_draft = prefs.currency.clone().unwrap_or_else(|| "$".into());
        self.battery_draft = prefs
            .battery_wh
            .map(|b| format!("{b:.0}"))
            .unwrap_or_default();
        self.saved = prefs;
        self.dish_id = Some(dish_id.to_owned());
        self.folder = Some(folder.to_path_buf());
        self.status = None;
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        dish_id: &str,
        folder: &std::path::Path,
        live_watts: Option<f64>,
    ) {
        self.sync(dish_id, folder);
        crate::look::card(ui, "Energy cost & off-grid battery", |ui| {
            if let (Some(watts), Some(wh)) = (live_watts, self.saved.battery_wh)
                && let Some(hours) =
                    uplook_recorder::energy_prefs::estimate_battery_hours(watts, wh)
            {
                let total_min = (hours * 60.0).round() as u64;
                let (h, m) = (total_min / 60, total_min % 60);
                let dur = if h > 0 {
                    format!("~{h}h {m:02}m")
                } else {
                    format!("~{m}m")
                };
                status_text(
                    ui,
                    good(),
                    &format!(
                        "Estimated battery runtime: {dur} on {wh:.0} Wh at {watts:.0} W (estimate)"
                    ),
                );
                ui.add_space(4.0);
            }
            ui.label(
                RichText::new(
                    "Optional local settings for Activity electricity cost estimates and battery runtime.",
                )
                .color(muted())
                .size(12.0),
            );
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                ui.label(RichText::new("Currency").color(muted()).size(12.5));
                ui.add(egui::TextEdit::singleline(&mut self.currency_draft).desired_width(42.0));
                ui.label(RichText::new("Rate per kWh").color(muted()).size(12.5));
                ui.add(
                    egui::TextEdit::singleline(&mut self.rate_draft)
                        .desired_width(78.0)
                        .hint_text("0.15"),
                );
                ui.label(RichText::new("Battery (Wh)").color(muted()).size(12.5));
                ui.add(
                    egui::TextEdit::singleline(&mut self.battery_draft)
                        .desired_width(78.0)
                        .hint_text("1024"),
                );
            });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if crate::look::outlined_button(ui, "Save").clicked() {
                    let rate_s = self.rate_draft.trim();
                    let batt_s = self.battery_draft.trim();
                    let rate = if rate_s.is_empty() {
                        Ok(None)
                    } else {
                        rate_s
                            .parse::<f64>()
                            .ok()
                            .filter(|v| v.is_finite() && *v > 0.0)
                            .map(Some)
                            .ok_or("Enter a positive rate per kWh (or leave blank).")
                    };
                    let batt = if batt_s.is_empty() {
                        Ok(None)
                    } else {
                        batt_s
                            .parse::<f64>()
                            .ok()
                            .filter(|v| v.is_finite() && *v > 0.0)
                            .map(Some)
                            .ok_or("Enter a positive battery capacity in Wh (or leave blank).")
                    };
                    match (rate, batt) {
                        (Ok(rate_per_kwh), Ok(battery_wh)) => {
                            let currency = Some(self.currency_draft.trim().to_owned())
                                .filter(|s| !s.is_empty());
                            let prefs = uplook_recorder::energy_prefs::DishEnergyPrefs {
                                rate_per_kwh,
                                currency,
                                battery_wh,
                            };
                            match uplook_recorder::energy_prefs::save_dish(
                                folder,
                                dish_id,
                                prefs.clone(),
                            ) {
                                Ok(()) => {
                                    self.saved = prefs;
                                    self.status = Some((true, "Saved.".into()));
                                }
                                Err(err) => self.status = Some((false, err)),
                            }
                        }
                        (Err(msg), _) | (_, Err(msg)) => {
                            self.status = Some((false, msg.to_owned()));
                        }
                    }
                }
                if !self.saved.is_empty() && crate::look::text_button(ui, "Clear").clicked() {
                    let empty = uplook_recorder::energy_prefs::DishEnergyPrefs::default();
                    match uplook_recorder::energy_prefs::save_dish(folder, dish_id, empty.clone()) {
                        Ok(()) => {
                            self.saved = empty;
                            self.rate_draft.clear();
                            self.battery_draft.clear();
                            self.status = Some((true, "Cleared.".into()));
                        }
                        Err(err) => self.status = Some((false, err)),
                    }
                }
            });
            if let Some((ok, msg)) = &self.status {
                ui.add_space(4.0);
                status_text(ui, if *ok { good() } else { critical() }, msg);
            }
        });
    }
}

pub fn show(
    ui: &mut egui::Ui,
    shown: &Shown,
    location: &mut crate::location::LocationPanel,
    loc_ctx: &DishLocationContext<'_>,
    moved: Option<&mut crate::insights::MoveCard>,
    firmware: Option<&mut crate::insights::FirmwareCard>,
    energy_panel: Option<(&mut EnergyBatteryPanel, &std::path::Path)>,
) -> DishAction {
    let mut action = DishAction::None;
    let status = &shown.status;
    if !status.is_object() {
        ui.label(RichText::new("Your dish has not reported yet.").color(muted()));
        return DishAction::None;
    }
    let aim_data = alignment(status);
    let (badge_color, badge_text, verdict) = if !aim_data.is_valid {
        (
            amber(),
            "Calibrating",
            "Your dish is still working out which way it faces.",
        )
    } else if aim_data.is_aligned {
        (
            good(),
            "Aligned",
            "Your dish is pointed well, so you don't need to move it.",
        )
    } else {
        (
            critical(),
            "Needs adjustment",
            "Your dish needs turning toward the dashed line.",
        )
    };

    egui::ScrollArea::vertical().show(ui, |ui| {
        card_header(
            ui,
            "Alignment",
            |ui| {
                status_text(ui, badge_color, badge_text);
            },
            |ui| aim(ui, &aim_data, status, badge_color, verdict, loc_ctx.read),
        );
        ui.add_space(12.0);
        if let (Some(moved), Some(dish)) = (moved, loc_ctx.dish_id) {
            moved.show(ui, dish);
            ui.add_space(12.0);
        }
        if let (Some(firmware), Some(dish)) = (firmware, loc_ctx.dish_id) {
            let folder_override = energy_panel.as_ref().map(|(_, f)| *f);
            firmware.show(ui, dish, folder_override);
            ui.add_space(12.0);
        }
        if let (Some((panel, folder)), Some(dish)) = (energy_panel, loc_ctx.dish_id) {
            let live_watts = shown
                .samples
                .last()
                .map(|s| s.power_w)
                .filter(|w| w.is_finite());
            panel.show(ui, dish, folder, live_watts);
            ui.add_space(12.0);
        }
        card_header(
            ui,
            "Terminal",
            |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if crate::look::outlined_button(ui, "Setup helper").clicked() {
                        action = DishAction::OpenSetupHelper;
                    }
                    if crate::look::outlined_button(ui, "Dish settings").clicked() {
                        action = DishAction::OpenSettings;
                    }
                });
            },
            |ui| {
                let info = &status["deviceInfo"];
                let gps = &status["gpsStats"];
                let owned = |value: &Value| value.as_str().unwrap_or("—").to_owned();
                let (fix, fix_color) = if gps["gpsValid"] == true {
                    let seen = uplook_cloud::number(&gps["gpsSats"]).unwrap_or(0.0);
                    (format!("locked, {seen} satellites"), good())
                } else {
                    ("no fix".into(), amber())
                };
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 18.0;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        ui.label(RichText::new("Firmware").color(muted()).size(12.5));
                        ui.label(
                            RichText::new(owned(&info["softwareVersion"]))
                                .color(text())
                                .size(12.5),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        ui.label(RichText::new("GPS").color(muted()).size(12.5));
                        ui.label(RichText::new(fix).color(fix_color).size(12.5));
                    });
                });
                ui.add_space(8.0);
                egui::CollapsingHeader::new(RichText::new("Details").color(muted()).size(12.5))
                    .id_salt("dish_terminal_details")
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.add_space(4.0);
                        terminal(ui, status);
                    });
            },
        );
        ui.add_space(12.0);
        location.show(
            ui,
            loc_ctx.dish_id,
            loc_ctx.dish_name,
            loc_ctx.h3_cell_id,
            loc_ctx.plan,
        );
    });
    action
}

fn aim(
    ui: &mut egui::Ui,
    aim: &Alignment,
    status: &Value,
    color: Color32,
    verdict: &str,
    read: Option<(Option<f64>, bool)>,
) {
    ui.label(RichText::new(verdict).color(muted()).size(13.0));
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        line_key(ui, color, false, "Your dish now");
        ui.add_space(12.0);
        line_key(ui, primary(), true, "Starlink's ideal aim");
    });
    if let Some((Some(at), failed)) = read {
        let age = crate::look::time_since(at);
        let (text, color) = if failed {
            (
                format!("Couldn't get a new reading. This one is from {age}."),
                amber(),
            )
        } else {
            (
                format!("Your dish reported this {age}. Uplook checks every minute."),
                muted(),
            )
        };
        ui.label(RichText::new(text).color(color).size(12.0));
    }
    ui.add_space(10.0);
    ui.columns(3, |columns| {
        rotation_dial(&mut columns[0], aim, color);
        tilt_dial(&mut columns[1], aim, color);
        let ui = &mut columns[2];
        let side = if aim.azimuth_error_deg > 0.0 {
            "anticlockwise"
        } else {
            "clockwise"
        };
        // Measured against one exact angle, when any in the good range will do.
        if !aim.is_aligned {
            let turn = format!("{:.1}° {side}", aim.azimuth_error_deg.abs());
            fact(ui, "Turn to be exact", &turn, text());
        }
        if let Some(ideal) = aim.desired_elevation_deg.filter(|_| !aim.is_aligned) {
            let error = aim.elevation_deg - ideal;
            let way = if error > 0.0 { "down" } else { "up" };
            fact(
                ui,
                "Tilt to be exact",
                &format!("{:.1}° {way}", error.abs()),
                text(),
            );
        }
        let band = format!(
            "{:.0}° to {:.0}°",
            aim.lowest_good_elevation_deg, aim.highest_good_elevation_deg
        );
        fact(ui, "Good elevation", &band, text());
        if aim.is_aligned {
            ui.label(
                RichText::new("Any tilt in this range is fine.")
                    .color(muted())
                    .size(12.0),
            );
        } else {
            fact(
                ui,
                "Off target by",
                &format!("{:.1}°", aim.pointing_error_deg),
                text(),
            );
        }
        fact(
            ui,
            "Dish tilt from flat",
            &format!("{:.1}°", aim.tilt_deg),
            text(),
        );
        if let Some(unsure) = status["alignmentStats"]["attitudeUncertaintyDeg"].as_f64() {
            fact(ui, "Sure to within", &format!("{unsure:.1}°"), text());
        }
    });
}

/// What a line on the dials stands for.
fn line_key(ui: &mut egui::Ui, color: Color32, is_dashed: bool, text: &str) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(24.0, 14.0), Sense::hover());
    if is_dashed {
        dashed(ui, rect.left_center(), rect.right_center());
    } else {
        ui.painter().line_segment(
            [rect.left_center(), rect.right_center()],
            Stroke::new(2.8, color),
        );
    }
    ui.label(RichText::new(text).color(crate::look::text()).size(12.5));
}

fn dashed(ui: &egui::Ui, from: Pos2, to: Pos2) {
    let stroke = Stroke::new(1.5, primary());
    ui.painter()
        .extend(Shape::dashed_line(&[from, to], stroke, 5.0, 4.0));
}

fn caption(ui: &egui::Ui, at: Pos2, text: String) {
    ui.painter().text(
        at,
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(13.0),
        crate::look::text(),
    );
}

/// Seen from above, north at the top.
fn rotation_dial(ui: &mut egui::Ui, aim: &Alignment, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 224.0), Sense::hover());
    let (center, radius) = (rect.center() - egui::vec2(0.0, 14.0), 78.0);
    let toward = |deg: f64, distance: f32| {
        let (sin, cos) = (deg.to_radians() as f32).sin_cos();
        center + egui::vec2(sin, -cos) * distance
    };
    let p = ui.painter();

    // Instrument face + concentric range rings
    p.circle_filled(center, radius, canvas());
    p.circle_stroke(center, radius, Stroke::new(1.2, outline()));
    p.circle_stroke(
        center,
        radius * 0.65,
        Stroke::new(1.0, outline().gamma_multiply(0.45)),
    );
    p.circle_stroke(
        center,
        radius * 0.32,
        Stroke::new(1.0, outline().gamma_multiply(0.3)),
    );

    // Subtle degree ticks around the bezel
    for i in 0..24 {
        let deg = f64::from(i) * 15.0;
        let major = i % 6 == 0;
        let inner = if major { radius - 7.0 } else { radius - 4.0 };
        let tick_color = if major {
            muted().gamma_multiply(0.75)
        } else {
            outline()
        };
        p.line_segment(
            [toward(deg, inner), toward(deg, radius)],
            Stroke::new(if major { 1.4 } else { 1.0 }, tick_color),
        );
    }

    for (deg, name) in [(0.0, "N"), (90.0, "E"), (180.0, "S"), (270.0, "W")] {
        let label_color = if deg == 0.0 { primary() } else { muted() };
        p.text(
            toward(deg, radius + 13.0),
            Align2::CENTER_CENTER,
            name,
            FontId::proportional(11.5),
            label_color,
        );
    }

    // Target bearing vector + rim reticle
    let target_tip = toward(aim.desired_azimuth_deg, radius);
    dashed(ui, center, target_tip);
    p.circle_stroke(target_tip, 4.0, Stroke::new(1.5, primary()));

    // Current azimuth needle + hub
    let tip = toward(aim.azimuth_deg, radius - 8.0);
    p.line_segment([center, tip], Stroke::new(2.8, color));
    p.circle_filled(center, 4.0, color);

    let heading = aim.azimuth_deg.rem_euclid(360.0);
    caption(
        ui,
        egui::pos2(center.x, rect.bottom() - 8.0),
        format!(
            "Facing {heading:.0}° · ideal {:.0}°",
            aim.desired_azimuth_deg.rem_euclid(360.0)
        ),
    );
}

/// Seen from the side: the horizon is level, and straight up is 90°.
fn tilt_dial(ui: &mut egui::Ui, aim: &Alignment, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 224.0), Sense::hover());
    let radius = 142.0;
    let corner = egui::pos2(rect.center().x - radius / 2.0, rect.bottom() - 34.0);
    let toward = |deg: f64, distance: f32| {
        let (sin, cos) = (deg.to_radians() as f32).sin_cos();
        corner + egui::vec2(cos, -sin) * distance
    };
    let arc = |from: f64, to: f64, distance: f32| -> Vec<Pos2> {
        (0..=32)
            .map(|step| toward(from + (to - from) * f64::from(step) / 32.0, distance))
            .collect()
    };
    let p = ui.painter();

    // Subtle filled quadrant backdrop
    let mut quad = vec![corner];
    quad.extend(arc(0.0, 90.0, radius));
    p.add(Shape::Path(PathShape::convex_polygon(
        quad,
        canvas(),
        Stroke::NONE,
    )));

    // Translucent good-elevation sector fill
    let mut sector = vec![corner];
    sector.extend(arc(
        aim.lowest_good_elevation_deg,
        aim.highest_good_elevation_deg,
        radius,
    ));
    p.add(Shape::Path(PathShape::convex_polygon(
        sector,
        good().gamma_multiply(0.11),
        Stroke::NONE,
    )));

    let edge = Stroke::new(1.2, outline());
    p.line(arc(0.0, 90.0, radius), edge);
    p.line(
        arc(0.0, 90.0, radius * 0.6),
        Stroke::new(1.0, outline().gamma_multiply(0.4)),
    );
    p.line_segment([corner, toward(0.0, radius)], edge);
    p.line_segment([corner, toward(90.0, radius)], edge);

    for deg in [0.0, 30.0, 60.0, 90.0] {
        p.line_segment(
            [toward(deg, radius - 6.0), toward(deg, radius)],
            Stroke::new(1.2, muted().gamma_multiply(0.65)),
        );
    }

    let band = arc(
        aim.lowest_good_elevation_deg,
        aim.highest_good_elevation_deg,
        radius,
    );
    p.line(band, Stroke::new(5.0, good().gamma_multiply(0.75)));

    if let Some(ideal) = aim.desired_elevation_deg {
        let target_tip = toward(ideal, radius);
        dashed(ui, corner, target_tip);
        p.circle_stroke(target_tip, 4.0, Stroke::new(1.5, primary()));
    }

    let tip = toward(aim.elevation_deg, radius - 8.0);
    p.line_segment([corner, tip], Stroke::new(2.8, color));
    p.circle_filled(corner, 4.0, color);

    caption(
        ui,
        egui::pos2(rect.center().x, rect.bottom() - 8.0),
        match aim.desired_elevation_deg {
            Some(ideal) => format!("Tilted {:.0}° up · ideal {ideal:.0}°", aim.elevation_deg),
            None => format!("Tilted {:.0}° up", aim.elevation_deg),
        },
    );
}

fn words(value: &Value, prefix: &str) -> String {
    let Some(text) = value.as_str() else {
        return "—".into();
    };
    text.trim_start_matches(prefix)
        .replace('_', " ")
        .to_lowercase()
}

fn terminal(ui: &mut egui::Ui, status: &Value) {
    let info = &status["deviceInfo"];
    let gps = &status["gpsStats"];
    let owned = |value: &Value| value.as_str().unwrap_or("—").to_owned();
    // Numbers arrive as numbers or as text.
    let number = |value: &Value| uplook_cloud::number(value);
    let signal = if status["isSnrPersistentlyLow"] == true {
        ("weather affecting signal", amber())
    } else if status["isSnrAboveNoiseFloor"] == true {
        ("normal", good())
    } else {
        ("not reported", muted())
    };
    let class = match (status["classOfService"].as_str(), &status["mobilityClass"]) {
        (Some("CONSUMER"), class) if class == "NOMADIC" || class == "MOBILE" => "roam".into(),
        (Some("CONSUMER"), _) => "residential".into(),
        _ => words(&status["classOfService"], ""),
    };
    const READY_KEYS: [&str; 6] = ["cady", "scp", "l1l2", "xphy", "aap", "rf"];
    let (parts, parts_color) = match status["readyStates"].as_object() {
        Some(states) => {
            let waiting: Vec<&str> = READY_KEYS
                .into_iter()
                .filter(|k| states.get(*k) != Some(&Value::Bool(true)))
                .collect();
            if waiting.is_empty() {
                ("all ready".into(), good())
            } else {
                (format!("waiting for {}", waiting.join(", ")), amber())
            }
        }
        None => ("not reported".into(), muted()),
    };
    let (fix, fix_color) = if gps["gpsValid"] == true {
        let seen = number(&gps["gpsSats"]).unwrap_or(0.0);
        (format!("locked, {seen} satellites"), good())
    } else {
        ("no fix".into(), amber())
    };
    let routers = status["connectedRouters"].as_array().map_or(0, Vec::len);
    let limit = match status["dlBandwidthRestrictedReason"].as_str() {
        None | Some("NO_LIMIT") => "none".into(),
        Some(_) => words(&status["dlBandwidthRestrictedReason"], ""),
    };
    let ethernet = number(&status["ethSpeedMbps"]).map(|speed| format!("{speed} Mbps"));
    let boots = number(&info["bootcount"]).map(|count| count.to_string());
    let up = number(&status["deviceState"]["uptimeS"]).map(duration);
    let missing = || "—".to_owned();
    let facts = [
        ("Signal", signal.0.to_owned(), signal.1),
        ("Hardware", owned(&info["hardwareVersion"]), text()),
        ("Firmware", owned(&info["softwareVersion"]), text()),
        (
            "Software update",
            words(&status["softwareUpdateState"], ""),
            text(),
        ),
        ("Country", owned(&info["countryCode"]), text()),
        ("Uptime", up.unwrap_or_else(missing), text()),
        ("Times started", boots.unwrap_or_else(missing), text()),
        ("Service class", class, text()),
        ("GPS", fix, fix_color),
        ("Subsystems", parts, parts_color),
        ("Ethernet link", ethernet.unwrap_or_else(missing), text()),
        ("Routers and mesh nodes", routers.to_string(), text()),
        ("Speed limit", limit, text()),
        ("NAT", words(&status["natFlag"], "NAT_"), text()),
    ];
    ui.spacing_mut().item_spacing.x = 32.0;
    ui.columns(2, |columns| {
        for (at, (label, value, color)) in facts.iter().enumerate() {
            fact(&mut columns[at % 2], label, value, *color);
        }
    });
}
