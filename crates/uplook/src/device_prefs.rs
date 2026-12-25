//! Per-dish device preferences: chosen host computer (so Uplook never pauses itself)
//! and reversible joined device records. Stored separately from `history.db`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use uplook_core::client_rates::usage_key;
use uplook_core::host_identity::{HostNetworkIdentity, client_is_host, identity_from_env};

const PREFS_FILE: &str = "device-prefs.json";

static FAKE_HOST_IP_OVERRIDE: Mutex<Option<String>> = Mutex::new(None);

/// Test-only hook for local fake-Starlink runs so host-protection tests never depend on external env vars.
pub fn set_fake_host_ip_override(ip: Option<String>) {
    if let Ok(mut guard) = FAKE_HOST_IP_OVERRIDE.lock() {
        *guard = ip;
    }
}

/// Platform-appropriate label for this computer ("This Mac" on macOS).
pub const HOST_SHORT_LABEL: &str = if cfg!(target_os = "macos") {
    "This Mac"
} else {
    "This PC"
};

pub const HOST_CLEAR_LABEL: &str = if cfg!(target_os = "macos") {
    "Clear Mac"
} else {
    "Clear PC"
};

pub const HOST_LONG_LABEL: &str = if cfg!(target_os = "macos") {
    "This Mac"
} else {
    "This computer"
};

pub const HOST_THIS_LOWER: &str = if cfg!(target_os = "macos") {
    "this Mac"
} else {
    "this computer"
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DishDevicePrefs {
    /// Device key explicitly marked by the user as "This computer" for this dish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_client_key: Option<String>,
    /// Reversible manual joins `(from_key, to_key)` on this dish.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joined: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePrefs {
    #[serde(default)]
    dishes: HashMap<String, DishDevicePrefs>,
}

impl DevicePrefs {
    pub fn load(folder: Option<&PathBuf>) -> Self {
        let Some(path) = folder.map(|f| f.join(PREFS_FILE)) else {
            return Self::default();
        };
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, folder: Option<&PathBuf>) {
        let Some(path) = folder.map(|f| f.join(PREFS_FILE)) else {
            return;
        };
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, text);
        }
    }

    pub fn dish(&self, dish_id: &str) -> DishDevicePrefs {
        self.dishes.get(dish_id).cloned().unwrap_or_default()
    }

    pub fn set_host(&mut self, dish_id: &str, client_key: Option<String>) {
        self.dishes
            .entry(dish_id.to_owned())
            .or_default()
            .host_client_key = client_key;
    }

    pub fn add_join(&mut self, dish_id: &str, from_key: String, to_key: String) -> bool {
        if from_key == to_key {
            return false;
        }
        let entry = self.dishes.entry(dish_id.to_owned()).or_default();
        // Prevent cycles.
        if resolve_joined_key(&entry.joined, &to_key) == from_key {
            return false;
        }
        entry.joined.retain(|(f, _)| f != &from_key);
        entry.joined.push((from_key, to_key));
        true
    }

    pub fn undo_join(&mut self, dish_id: &str, from_key: &str) -> bool {
        let Some(entry) = self.dishes.get_mut(dish_id) else {
            return false;
        };
        let before = entry.joined.len();
        entry.joined.retain(|(f, _)| f != from_key);
        entry.joined.len() != before
    }
}

/// Follow manual join pairs safely (bounded to avoid loops).
pub fn resolve_joined_key(joined: &[(String, String)], key: &str) -> String {
    let mut current = key;
    for _ in 0..32 {
        match joined.iter().find(|(from, _)| from == current) {
            Some((_, to)) if to != current => current = to.as_str(),
            _ => break,
        }
    }
    current.to_owned()
}

/// All keys connected to `key` through manual joins (in either direction).
pub fn joined_component(joined: &[(String, String)], seed: &str) -> HashSet<String> {
    let mut group = HashSet::new();
    group.insert(seed.to_owned());
    let mut changed = true;
    while changed {
        changed = false;
        for (from, to) in joined {
            if group.contains(from) && group.insert(to.clone()) {
                changed = true;
            }
            if group.contains(to) && group.insert(from.clone()) {
                changed = true;
            }
        }
    }
    group
}

/// Every client key that represents this computer:
/// - ALL live entries matching `client_is_host` (WiFi, Ethernet, IPv4, IPv6, MAC)
/// - the user-picked host key for this dish (even if it differs from auto-detected)
/// - ANY record joined with any of the above.
pub fn host_key_set(
    clients: &[Value],
    auto_host: &HostNetworkIdentity,
    chosen_host: Option<&str>,
    joined: &[(String, String)],
) -> HashSet<String> {
    let mut keys = HashSet::new();
    if let Some(chosen) = chosen_host {
        keys.insert(chosen.to_owned());
    }
    for client in clients {
        if client_is_host(client, auto_host) {
            keys.insert(usage_key(
                client["clientId"].as_u64(),
                client["macAddress"].as_str(),
            ));
        }
    }
    // Expand transitively across manual joins in both directions.
    let initial: Vec<String> = keys.iter().cloned().collect();
    for k in initial {
        keys.extend(joined_component(joined, &k));
    }
    keys
}

/// True if this live client is the computer Uplook runs on (by manual choice, auto-detection, or join).
#[allow(dead_code)]
pub fn is_host_client(
    client: &Value,
    key: &str,
    auto_host: &HostNetworkIdentity,
    chosen_host: Option<&str>,
) -> bool {
    chosen_host == Some(key) || client_is_host(client, auto_host)
}

/// Detect local IP and MAC addresses of this computer so Uplook never pauses itself.
/// Never reads or logs credentials.
pub fn detect_host_identity() -> HostNetworkIdentity {
    if let Ok(guard) = FAKE_HOST_IP_OVERRIDE.lock()
        && let Some(ip) = guard.clone()
    {
        return HostNetworkIdentity {
            mac_addresses: Vec::new(),
            ip_addresses: vec![ip],
            client_id: None,
        };
    }
    if let Some(env_id) = identity_from_env(|name| std::env::var(name).ok()) {
        return env_id;
    }
    let mut macs = Vec::new();
    let mut ips = Vec::new();

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        if let Ok(output) = Command::new("ifconfig").output()
            && output.status.success()
        {
            parse_ifconfig(
                &String::from_utf8_lossy(&output.stdout),
                &mut macs,
                &mut ips,
            );
        }
    }

    macs.sort();
    macs.dedup();
    ips.sort();
    ips.dedup();
    HostNetworkIdentity {
        mac_addresses: macs,
        ip_addresses: ips,
        client_id: None,
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn parse_ifconfig(text: &str, macs: &mut Vec<String>, ips: &mut Vec<String>) {
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("ether ") {
            if let Some(mac) = rest.split_whitespace().next()
                && mac.contains(':')
            {
                macs.push(mac.to_lowercase());
            }
        } else if let Some(rest) = line.strip_prefix("inet ") {
            if let Some(ip) = rest.split_whitespace().next()
                && !ip.starts_with("127.")
                && !ip.starts_with("169.254.")
            {
                ips.push(ip.to_owned());
            }
        } else if let Some(rest) = line.strip_prefix("inet6 ")
            && let Some(ip) = rest.split_whitespace().next()
        {
            let clean = ip.split('%').next().unwrap_or(ip).to_lowercase();
            if clean != "::1" && !clean.starts_with("fe80:") {
                ips.push(clean);
            }
        }
    }
}
