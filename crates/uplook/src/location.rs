//! Approximate dish location resolved strictly from data already fetched from Starlink
//! (`H3CellId` in telemetry and `serviceAddress.geoLocation` on the service line) or a
//! user-entered location stored locally with `0600` permissions.
//!
//! No new Starlink requests, no map tile requests, and no coordinates written to logs
//! or debug snapshots.

use crate::device_prefs::HOST_THIS_LOWER;
use crate::look::{
    amber, card, critical, good, muted, outline, outlined_button, primary_button, surface_alt,
    text, text_button,
};
use eframe::egui::{self, RichText};
use h3o::{CellIndex, LatLng};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use uplook_cloud::{ServiceLine, number, write_private_json};

pub const LOCATIONS_FILE: &str = "dish-locations.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationSource {
    /// Entered by the user for this dish (stored only on this computer).
    Manual,
    /// Decoded from Starlink's `H3CellId` telemetry column (hexagonal area, not exact GPS).
    H3Cell { resolution: u8 },
    /// `serviceAddress.geoLocation` from the dish's service line.
    RegisteredAddress,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DishLocation {
    pub lat: f64,
    pub lon: f64,
    pub source: LocationSource,
}

impl DishLocation {
    /// Plain-language description of where this approximate location came from.
    pub fn source_note(&self) -> String {
        match self.source {
            LocationSource::Manual => {
                format!("Your entered location (approximate — stored only on {HOST_THIS_LOWER}).")
            }
            LocationSource::H3Cell { resolution } => {
                let r = h3_cell_approx_radius_km(resolution);
                if r >= 1.0 {
                    format!(
                        "Approximate area from Starlink (within about {r:.0} km, not exact GPS)."
                    )
                } else {
                    format!(
                        "Approximate area from Starlink (within about {:.0} m, not exact GPS).",
                        r * 1000.0
                    )
                }
            }
            LocationSource::RegisteredAddress => {
                "Registered service address (approximate, not exact GPS).".to_owned()
            }
        }
    }

    pub fn formatted_coords(&self) -> String {
        let decimals = match self.source {
            LocationSource::H3Cell { resolution } if resolution <= 6 => 2,
            LocationSource::H3Cell { .. } => 3,
            LocationSource::RegisteredAddress | LocationSource::Manual => 4,
        };
        let lat_dir = if self.lat >= 0.0 { "N" } else { "S" };
        let lon_dir = if self.lon >= 0.0 { "E" } else { "W" };
        format!(
            "{:.prec$}° {lat_dir}, {:.prec$}° {lon_dir}",
            self.lat.abs(),
            self.lon.abs(),
            prec = decimals
        )
    }
}

/// Average H3 hexagon edge length (~circumradius) in km for resolutions 0–15.
pub fn h3_cell_approx_radius_km(resolution: u8) -> f64 {
    const EDGE_KM: [f64; 16] = [
        1107.7, 418.7, 158.2, 59.8, 22.6, 8.54, 3.23, 1.22, 0.461, 0.174, 0.066, 0.025, 0.009,
        0.0036, 0.0013, 0.0005,
    ];
    EDGE_KM[(resolution as usize).min(EDGE_KM.len() - 1)]
}

/// Parse an H3 cell index from JSON (supports `u64`, decimal string, or hex string).
/// Returns `None` if invalid (for instance if an upstream float64 rounded the bits).
pub fn parse_h3_cell(value: &Value) -> Option<DishLocation> {
    let raw: u64 = match value {
        Value::Number(n) => n.as_u64()?,
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Some(hex) = trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
            {
                u64::from_str_radix(hex, 16).ok()?
            } else if trimmed.bytes().all(|b| b.is_ascii_digit()) {
                trimmed
                    .parse::<u64>()
                    .ok()
                    .or_else(|| u64::from_str_radix(trimmed, 16).ok())?
            } else {
                u64::from_str_radix(trimmed, 16).ok()?
            }
        }
        _ => return None,
    };
    if raw == 0 {
        return None;
    }
    let cell = CellIndex::try_from(raw).ok()?;
    let ll = LatLng::from(cell);
    let (lat, lon) = (ll.lat(), ll.lng());
    if !valid_coords(lat, lon) || (lat == 0.0 && lon == 0.0) {
        return None;
    }
    Some(DishLocation {
        lat,
        lon,
        source: LocationSource::H3Cell {
            resolution: cell.resolution().into(),
        },
    })
}

/// Parse `serviceAddress.geoLocation` from a service line's `plan` JSON.
pub fn parse_geo_location(plan: &Value) -> Option<DishLocation> {
    let geo = plan.get("serviceAddress")?.get("geoLocation")?;
    let lat = geo
        .get("latitude")
        .or_else(|| geo.get("lat"))
        .and_then(number)?;
    let lon = geo
        .get("longitude")
        .or_else(|| geo.get("lon"))
        .or_else(|| geo.get("lng"))
        .and_then(number)?;
    if !valid_coords(lat, lon) || (lat == 0.0 && lon == 0.0) {
        return None;
    }
    Some(DishLocation {
        lat,
        lon,
        source: LocationSource::RegisteredAddress,
    })
}

pub fn valid_coords(lat: f64, lon: f64) -> bool {
    lat.is_finite()
        && lon.is_finite()
        && (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
}

/// Resolve dish location in priority order:
/// 1. User-entered location for this dish
/// 2. H3 area from telemetry (`H3CellId`)
/// 3. Registered address (`serviceAddress.geoLocation`)
pub fn resolve_dish_location(
    manual: Option<(f64, f64)>,
    h3_value: Option<&Value>,
    plan: Option<&ServiceLine>,
) -> Option<DishLocation> {
    if let Some((lat, lon)) = manual
        && valid_coords(lat, lon)
    {
        return Some(DishLocation {
            lat,
            lon,
            source: LocationSource::Manual,
        });
    }
    if let Some(h3) = h3_value
        && let Some(loc) = parse_h3_cell(h3)
    {
        return Some(loc);
    }
    if let Some(line) = plan
        && let Some(loc) = parse_geo_location(&line.plan)
    {
        return Some(loc);
    }
    None
}

/// Build an Apple Maps URL (only opened when the user clicks "Open in Apple Maps").
pub fn apple_maps_url(loc: &DishLocation, label: &str) -> String {
    let encoded: String = label
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            b' ' => "+".to_owned(),
            other => format!("%{other:02X}"),
        })
        .collect();
    format!(
        "https://maps.apple.com/?ll={:.4},{:.4}&q={encoded}",
        loc.lat, loc.lon
    )
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct SavedCoords {
    lat: f64,
    lon: f64,
}

/// Per-dish manual location store (`0600` on Unix) and Dish page UI state.
/// Coordinates are hidden until the user clicks "Show location", and reset to hidden
/// whenever the selected dish changes.
pub struct LocationPanel {
    folder: Option<PathBuf>,
    manual: HashMap<String, SavedCoords>,
    active_dish: Option<String>,
    revealed: bool,
    editing: bool,
    lat_input: String,
    lon_input: String,
    status: Option<(bool, String)>,
}

impl Default for LocationPanel {
    fn default() -> Self {
        let folder = uplook_recorder::folder().ok();
        let manual = folder
            .as_deref()
            .and_then(|dir| fs::read_to_string(dir.join(LOCATIONS_FILE)).ok())
            .and_then(|text| serde_json::from_str::<HashMap<String, SavedCoords>>(&text).ok())
            .unwrap_or_default();
        Self {
            folder,
            manual,
            active_dish: None,
            revealed: false,
            editing: false,
            lat_input: String::new(),
            lon_input: String::new(),
            status: None,
        }
    }
}

impl LocationPanel {
    pub fn use_temp_folder(&mut self, folder: Option<PathBuf>) {
        self.folder = folder;
        self.manual = self
            .folder
            .as_deref()
            .and_then(|dir| fs::read_to_string(dir.join(LOCATIONS_FILE)).ok())
            .and_then(|text| serde_json::from_str::<HashMap<String, SavedCoords>>(&text).ok())
            .unwrap_or_default();
    }

    pub fn manual_for(&self, dish_id: &str) -> Option<(f64, f64)> {
        self.manual
            .get(dish_id)
            .filter(|c| valid_coords(c.lat, c.lon))
            .map(|c| (c.lat, c.lon))
    }

    pub fn resolve(
        &self,
        dish_id: Option<&str>,
        h3_value: Option<&Value>,
        plan: Option<&ServiceLine>,
    ) -> Option<DishLocation> {
        let manual = dish_id.and_then(|id| self.manual_for(id));
        resolve_dish_location(manual, h3_value, plan)
    }

    fn sync_dish(&mut self, dish_id: Option<&str>) {
        let next = dish_id.map(str::to_owned);
        if next != self.active_dish {
            self.active_dish = next;
            // Always hide again when switching dishes.
            self.revealed = false;
            self.editing = false;
            self.status = None;
        }
    }

    fn save(&self) {
        if let Some(dir) = self.folder.as_deref() {
            let _ = write_private_json(dir, LOCATIONS_FILE, &self.manual);
        }
    }

    /// Render the "Location" card on the Dish page (hidden until "Show location" is clicked).
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        dish_id: Option<&str>,
        dish_name: &str,
        h3_value: Option<&Value>,
        plan: Option<&ServiceLine>,
    ) {
        self.sync_dish(dish_id);
        let manual = dish_id.and_then(|id| self.manual_for(id));
        let resolved = resolve_dish_location(manual, h3_value, plan);

        card(ui, "Location", |ui| {
            ui.label(
                RichText::new(format!(
                    "Approximate location for {dish_name}. Stays on {HOST_THIS_LOWER}; Uplook never loads map tiles."
                ))
                .color(muted())
                .size(12.0),
            );
            ui.add_space(8.0);

            if !self.revealed {
                ui.horizontal_wrapped(|ui| {
                    if outlined_button(ui, "Show location").clicked() {
                        self.revealed = true;
                        self.status = None;
                    }
                    ui.label(
                        RichText::new("Hidden until you ask to see it.")
                            .color(muted())
                            .size(12.0),
                    );
                });
                return;
            }

            if let Some(loc) = &resolved {
                ui.label(
                    RichText::new(loc.formatted_coords())
                        .color(text())
                        .size(16.0)
                        .strong(),
                );
                ui.add_space(2.0);
                ui.label(RichText::new(loc.source_note()).color(amber()).size(12.0));
                ui.add_space(8.0);
            } else {
                ui.label(
                    RichText::new(
                        "No approximate location is available yet from Starlink for this dish.",
                    )
                    .color(muted())
                    .size(12.5),
                );
                ui.add_space(8.0);
            }

            if let Some((is_err, msg)) = &self.status {
                let color = if *is_err { critical() } else { good() };
                ui.label(RichText::new(msg).color(color).size(12.0));
                ui.add_space(6.0);
            }

            if self.editing {
                egui::Frame::new()
                    .fill(surface_alt())
                    .stroke(egui::Stroke::new(1.0, outline().gamma_multiply(0.5)))
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("Enter approximate coordinates (latitude -90 to 90, longitude -180 to 180):")
                                .color(muted())
                                .size(12.0),
                        );
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Latitude").color(text()).size(12.0));
                            ui.add(
                                egui::TextEdit::singleline(&mut self.lat_input)
                                    .desired_width(110.0)
                                    .hint_text("e.g. 45.52"),
                            );
                            ui.label(RichText::new("Longitude").color(text()).size(12.0));
                            ui.add(
                                egui::TextEdit::singleline(&mut self.lon_input)
                                    .desired_width(110.0)
                                    .hint_text("e.g. -122.68"),
                            );
                        });
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            if primary_button(ui, "Save location").clicked() {
                                match (
                                    self.lat_input.trim().parse::<f64>(),
                                    self.lon_input.trim().parse::<f64>(),
                                ) {
                                    (Ok(lat), Ok(lon)) if valid_coords(lat, lon) => {
                                        if let Some(id) = dish_id {
                                            self.manual
                                                .insert(id.to_owned(), SavedCoords { lat, lon });
                                            self.save();
                                            self.editing = false;
                                            self.status = Some((
                                                false,
                                                format!("Saved on {HOST_THIS_LOWER}."),
                                            ));
                                        }
                                    }
                                    _ => {
                                        self.status = Some((
                                            true,
                                            "Enter a valid latitude (-90 to 90) and longitude (-180 to 180)."
                                                .into(),
                                        ));
                                    }
                                }
                            }
                            if outlined_button(ui, "Cancel").clicked() {
                                self.editing = false;
                                self.status = None;
                            }
                        });
                    });
                ui.add_space(8.0);
            }

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if let Some(loc) = &resolved {
                    let (map_label, map_url) = if cfg!(target_os = "macos") {
                        ("Open in Apple Maps", apple_maps_url(loc, dish_name))
                    } else {
                        (
                            "Open in OpenStreetMap",
                            format!(
                                "https://www.openstreetmap.org/?mlat={:.5}&mlon={:.5}#map=12/{:.5}/{:.5}",
                                loc.lat, loc.lon, loc.lat, loc.lon
                            ),
                        )
                    };
                    if outlined_button(ui, map_label).clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(map_url));
                    }
                }
                if !self.editing && outlined_button(ui, "Enter location").clicked() {
                    if let Some(loc) = &resolved {
                        self.lat_input = format!("{:.4}", loc.lat);
                        self.lon_input = format!("{:.4}", loc.lon);
                    } else {
                        self.lat_input.clear();
                        self.lon_input.clear();
                    }
                    self.editing = true;
                    self.status = None;
                }
                if manual.is_some()
                    && outlined_button(ui, "Clear").clicked()
                    && let Some(id) = dish_id
                {
                    self.manual.remove(id);
                    self.save();
                    self.editing = false;
                    self.status = Some((false, "Cleared your entered location.".into()));
                }
                if text_button(ui, "Hide location").clicked() {
                    self.revealed = false;
                    self.editing = false;
                    self.status = None;
                }
            });
        });
    }
}
