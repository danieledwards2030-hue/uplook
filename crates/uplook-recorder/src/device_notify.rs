//! Per-dish new-device and watched-device join/leave notifications.
//!
//! Uses only the router client list already fetched by the background recorder every
//! 5 minutes (no extra requests). Devices are identified by `clientId` (not MAC address,
//! which the router may partially hide). Never notifies about this computer.

use crate::host::{DevicePrefs, detect_host_identity, host_key_set};
use crate::store::Store;
use crate::{notify, shared_json, usage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use uplook_core::client_rates::usage_key;

const FILE_NAME: &str = "device-notify.json";
const LOCK_NAME: &str = "device-notify.lock";
/// Consecutive complete reads missing a watched device before alerting that it left.
const LEAVE_AFTER_MISSES: u32 = 3;
/// Gap longer than this means the Mac slept or the recorder was off — don't fire leave alerts.
const SLEEP_GAP_MS: f64 = 15.0 * 60_000.0;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct DishDeviceNotify {
    /// Off until the user turns it on.
    #[serde(default)]
    pub notify_new_devices: bool,
    /// True once the first complete client list (and any history devices) has been recorded.
    #[serde(default)]
    pub baseline_taken: bool,
    /// All `clientId`s ever seen on this dish's network.
    #[serde(default)]
    pub known_client_ids: HashSet<u64>,
    /// Devices newly discovered since the baseline that the user hasn't acknowledged yet.
    #[serde(default)]
    pub new_client_ids: HashSet<u64>,
    /// Devices the user asked to be notified about when they join or leave.
    #[serde(default)]
    pub watch_client_ids: HashSet<u64>,
    /// Watched `clientId`s currently considered present.
    #[serde(default)]
    pub present_client_ids: HashSet<u64>,
    /// Consecutive complete reads missing each watched `clientId`.
    #[serde(default)]
    pub missed_reads: HashMap<u64, u32>,
    /// Last display name seen for each `clientId` (used for leave notifications).
    #[serde(default)]
    pub last_names: HashMap<u64, String>,
    /// Timestamp of the last complete read processed for this dish.
    #[serde(default)]
    pub last_read_ms: Option<f64>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct DeviceNotifyFile {
    #[serde(default)]
    pub dishes: HashMap<String, DishDeviceNotify>,
}

pub fn load(folder: &Path) -> DeviceNotifyFile {
    shared_json::load(folder, FILE_NAME)
}

pub fn update(folder: &Path, mutator: impl FnOnce(&mut DeviceNotifyFile)) -> Result<(), String> {
    shared_json::update(folder, FILE_NAME, LOCK_NAME, mutator)
}

pub fn set_notify_new(folder: &Path, dish_id: &str, on: bool) -> Result<(), String> {
    update(folder, |data| {
        data.dishes
            .entry(dish_id.to_owned())
            .or_default()
            .notify_new_devices = on;
    })
}

pub fn set_watch_device(
    folder: &Path,
    dish_id: &str,
    client_id: u64,
    label: &str,
    currently_present: bool,
    on: bool,
) -> Result<(), String> {
    update(folder, |data| {
        let dish = data.dishes.entry(dish_id.to_owned()).or_default();
        if !label.is_empty() {
            dish.last_names.insert(client_id, label.to_owned());
        }
        if on {
            dish.watch_client_ids.insert(client_id);
            dish.missed_reads.remove(&client_id);
            if currently_present {
                dish.present_client_ids.insert(client_id);
            }
        } else {
            dish.watch_client_ids.remove(&client_id);
            dish.missed_reads.remove(&client_id);
            dish.present_client_ids.remove(&client_id);
        }
    })
}

pub fn acknowledge_new(folder: &Path, dish_id: &str, client_id: u64) -> Result<(), String> {
    update(folder, |data| {
        if let Some(dish) = data.dishes.get_mut(dish_id) {
            dish.new_client_ids.remove(&client_id);
        }
    })
}

fn client_display_name(client: &Value, client_id: u64) -> String {
    client["givenName"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| client["name"].as_str().filter(|s| !s.trim().is_empty()))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Device {client_id}"))
}

fn summarize_names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [a] => a.clone(),
        [a, b] => format!("{a} and {b}"),
        [a, b, c] => format!("{a}, {b} and {c}"),
        [a, b, rest @ ..] => format!("{a}, {b} and {} more", rest.len()),
    }
}

/// Processes one complete client list read from the background recorder.
/// Never sends alerts on the first complete list, on incomplete/empty reads,
/// after a sleeping Mac gap, or about this computer.
pub fn process_client_read(
    folder: &Path,
    store: &Store,
    dish_id: &str,
    clients: &[Value],
    now_ms: f64,
) {
    let devices: Vec<&Value> = clients
        .iter()
        .filter(|c| c.is_object() && usage::is_device(c))
        .collect();

    let mut present_map: HashMap<u64, (String, String)> = HashMap::new();
    for c in &devices {
        if let Some(cid) = c["clientId"].as_u64() {
            let ck = usage_key(Some(cid), c["macAddress"].as_str());
            present_map.insert(cid, (client_display_name(c, cid), ck));
        }
    }

    let prefs = DevicePrefs::load_from(folder).dish(dish_id);
    let auto_host = detect_host_identity();
    let host_keys = host_key_set(
        clients,
        &auto_host,
        prefs.host_client_key.as_deref(),
        &prefs.joined,
    );

    let mut new_joined: Vec<String> = Vec::new();
    let mut watched_joined: Vec<String> = Vec::new();
    let mut watched_left: Vec<String> = Vec::new();

    let saved = update(folder, |data| {
        let dish = data.dishes.entry(dish_id.to_owned()).or_default();

        // First complete list for this dish: remember every live device AND every device
        // already in history without sending any notifications.
        if !dish.baseline_taken {
            if present_map.is_empty() && devices.is_empty() {
                return;
            }
            let hist = usage::Usage::read(store, dish_id);
            for d in hist.devices {
                if let Some(cid) = d.client_id {
                    dish.known_client_ids.insert(cid);
                    if let Some(name) = d.name.filter(|s| !s.trim().is_empty()) {
                        dish.last_names.entry(cid).or_insert(name);
                    }
                }
            }
            for (&cid, (label, _)) in &present_map {
                dish.known_client_ids.insert(cid);
                dish.last_names.insert(cid, label.clone());
                if dish.watch_client_ids.contains(&cid) {
                    dish.present_client_ids.insert(cid);
                }
            }
            dish.baseline_taken = true;
            dish.last_read_ms = Some(now_ms);
            return;
        }

        // Empty list after devices were already seen looks like a router restart or
        // incomplete read — reset missed counts and never fire leave/join alerts.
        if present_map.is_empty() {
            dish.missed_reads.clear();
            return;
        }

        // Sleep or long gap: reset missed counts so waking never causes false leave alerts.
        let sleep_gap = dish
            .last_read_ms
            .is_some_and(|prev| now_ms - prev > SLEEP_GAP_MS);
        dish.last_read_ms = Some(now_ms);
        if sleep_gap {
            dish.missed_reads.clear();
        }

        // 1. Check newly seen devices (by clientId, skipping this computer).
        let mut sorted_present: Vec<u64> = present_map.keys().copied().collect();
        sorted_present.sort_unstable();
        for cid in &sorted_present {
            let (label, ck) = &present_map[cid];
            dish.last_names.insert(*cid, label.clone());
            if host_keys.contains(ck) {
                dish.known_client_ids.insert(*cid);
                dish.new_client_ids.remove(cid);
                continue;
            }
            if dish.known_client_ids.insert(*cid) {
                dish.new_client_ids.insert(*cid);
                if dish.notify_new_devices {
                    new_joined.push(label.clone());
                }
            }
        }

        // 2. Check watched devices for join/leave (3 consecutive complete reads to leave).
        let mut watched: Vec<u64> = dish.watch_client_ids.iter().copied().collect();
        watched.sort_unstable();
        for cid in watched {
            if let Some((label, ck)) = present_map.get(&cid) {
                dish.missed_reads.remove(&cid);
                let is_host = host_keys.contains(ck);
                let came_back = dish.present_client_ids.insert(cid);
                if came_back && !is_host && !sleep_gap {
                    watched_joined.push(label.clone());
                }
            } else if !sleep_gap && dish.present_client_ids.contains(&cid) {
                let misses = dish.missed_reads.entry(cid).or_insert(0);
                *misses = misses.saturating_add(1);
                if *misses >= LEAVE_AFTER_MISSES {
                    dish.missed_reads.remove(&cid);
                    dish.present_client_ids.remove(&cid);
                    let label = dish
                        .last_names
                        .get(&cid)
                        .cloned()
                        .unwrap_or_else(|| format!("Device {cid}"));
                    watched_left.push(label);
                }
            }
        }
    });
    // Unsaved, the same change would be seen and announced again at every read.
    if saved.is_err() {
        return;
    }

    if !new_joined.is_empty() {
        let title = if new_joined.len() == 1 {
            "New device joined".to_owned()
        } else {
            format!("{} new devices joined", new_joined.len())
        };
        let body = format!(
            "{} joined your network. Open Network to mark known or rename.",
            summarize_names(&new_joined)
        );
        notify::device_notice(&title, &body);
    }

    if !watched_joined.is_empty() {
        let title = if watched_joined.len() == 1 {
            "Device joined".to_owned()
        } else {
            format!("{} devices joined", watched_joined.len())
        };
        let body = format!(
            "{} connected to your network.",
            summarize_names(&watched_joined)
        );
        notify::device_notice(&title, &body);
    }

    if !watched_left.is_empty() {
        let title = if watched_left.len() == 1 {
            "Device left".to_owned()
        } else {
            format!("{} devices left", watched_left.len())
        };
        let body = format!("{} left your network.", summarize_names(&watched_left));
        notify::device_notice(&title, &body);
    }
}
