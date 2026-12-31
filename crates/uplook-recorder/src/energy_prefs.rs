//! Per-dish electricity rate and off-grid battery capacity preferences.
//! Stored locally in `energy-prefs.json` under its own file lock.

use crate::shared_json;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

pub const ENERGY_PREFS_FILE: &str = "energy-prefs.json";
const ENERGY_PREFS_LOCK: &str = "energy-prefs.lock";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DishEnergyPrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_per_kwh: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_wh: Option<f64>,
}

impl DishEnergyPrefs {
    pub fn is_empty(&self) -> bool {
        self.rate_per_kwh.is_none() && self.battery_wh.is_none()
    }

    pub fn currency_symbol(&self) -> &str {
        self.currency
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("$")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnergyPrefsFile {
    #[serde(default)]
    pub dishes: BTreeMap<String, DishEnergyPrefs>,
}

pub fn load(folder: &Path) -> EnergyPrefsFile {
    shared_json::load(folder, ENERGY_PREFS_FILE)
}

pub fn save_dish(folder: &Path, dish_id: &str, prefs: DishEnergyPrefs) -> Result<(), String> {
    let sanitized = DishEnergyPrefs {
        rate_per_kwh: prefs.rate_per_kwh.filter(|r| r.is_finite() && *r > 0.0),
        currency: prefs
            .currency
            .map(|c| c.trim().chars().take(4).collect::<String>())
            .filter(|c| !c.is_empty()),
        battery_wh: prefs.battery_wh.filter(|b| b.is_finite() && *b > 0.0),
    };
    shared_json::update(
        folder,
        ENERGY_PREFS_FILE,
        ENERGY_PREFS_LOCK,
        |file: &mut EnergyPrefsFile| {
            if sanitized.is_empty() {
                file.dishes.remove(dish_id);
            } else {
                file.dishes.insert(dish_id.to_owned(), sanitized);
            }
        },
    )
}

/// Format an estimated electricity cost for `kwh`, or `None` when no valid rate is set.
pub fn format_cost(kwh: f64, prefs: &DishEnergyPrefs) -> Option<String> {
    let rate = prefs.rate_per_kwh.filter(|r| r.is_finite() && *r > 0.0)?;
    if !kwh.is_finite() || kwh < 0.0 {
        return None;
    }
    let amount = kwh * rate;
    let symbol = prefs.currency_symbol();
    if amount > 0.0 && amount < 0.01 {
        Some(format!("{symbol}<0.01"))
    } else {
        Some(format!("{symbol}{amount:.2}"))
    }
}

/// Estimate off-grid runtime in hours from a battery capacity (Wh) and draw (W).
pub fn estimate_battery_hours(watts: f64, battery_wh: f64) -> Option<f64> {
    if !watts.is_finite() || watts <= 0.5 || !battery_wh.is_finite() || battery_wh <= 0.0 {
        return None;
    }
    Some(battery_wh / watts)
}
