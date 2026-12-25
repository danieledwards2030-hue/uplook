//! Redacted debug snapshot builder for Part 5B ("Copy debug data").
//! Uses only data already in memory (zero network requests) and strips login/account
//! details, addresses, GPS position, device IDs, serial numbers, MAC/IP addresses,
//! WiFi names, passwords, and user device names.

use serde_json::{Map, Value, json};
use uplook_recorder::dish_settings::DishConfigState;

/// Key names (lowercased, stripped of `_`/`-`) whose values must ALWAYS be removed.
const SENSITIVE_KEYS: &[&str] = &[
    "cookie",
    "token",
    "session",
    "auth",
    "authorization",
    "credential",
    "secret",
    "password",
    "passphrase",
    "psk",
    "wep",
    "wpakey",
    "key",
    "email",
    "phone",
    "account",
    "accountnumber",
    "accountreferenceid",
    "serviceline",
    "servicelinenumber",
    "address",
    "serviceaddress",
    "street",
    "city",
    "postal",
    "zip",
    "gps",
    "location",
    "lat",
    "lon",
    "lng",
    "latitude",
    "longitude",
    "altitude",
    "alt",
    "coords",
    "coordinates",
    "ecef",
    "lla",
    "serial",
    "serialnumber",
    "id",
    "deviceid",
    "dishid",
    "routerid",
    "targetid",
    "clientid",
    "nodeid",
    "parentid",
    "groupid",
    "ut",
    "kitnumber",
    "kit",
    "mac",
    "macaddress",
    "bssid",
    "ip",
    "ipaddress",
    "ipv4",
    "ipv6",
    "ipv4address",
    "ipv6address",
    "gateway",
    "dns",
    "subnet",
    "cidr",
    "ssid",
    "wifiname",
    "networkname",
    "givenname",
    "name",
    "hostname",
    "displayname",
    "nickname",
    "username",
    "owner",
    "basicservicesets",
    "networks",
    "clientconfigs",
    "clients",
    "meshconfigs",
    "mesh",
    "connectedrouters",
    "raw",
];

fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|c| *c != '_' && *c != '-')
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn is_sensitive_key(key: &str) -> bool {
    let norm = normalize_key(key);
    if SENSITIVE_KEYS.contains(&norm.as_str()) {
        return true;
    }
    norm.ends_with("id")
        || norm.ends_with("mac")
        || norm.ends_with("ip")
        || norm.ends_with("ssid")
        || norm.ends_with("password")
        || norm.ends_with("secret")
        || norm.ends_with("token")
        || norm.ends_with("serial")
        || norm.ends_with("address")
        || norm.ends_with("coords")
}

fn looks_like_mac(s: &str) -> bool {
    let parts: Vec<&str> = s.split([':', '-']).collect();
    parts.len() == 6
        && parts
            .iter()
            .all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()))
}

fn looks_like_ipv4(s: &str) -> bool {
    let mut parts = s.split('.');
    let mut count = 0;
    for p in &mut parts {
        if p.is_empty() || p.len() > 3 || !p.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        if p.parse::<u8>().is_err() {
            return false;
        }
        count += 1;
    }
    count == 4
}

fn looks_like_ipv6(s: &str) -> bool {
    s.contains(':')
        && s.len() >= 3
        && s.split(':').count() >= 3
        && s.parse::<std::net::Ipv6Addr>().is_ok()
}

fn looks_like_device_id(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.starts_with("ut") && s.len() >= 8 && s[2..].contains('-')
        || lower.starts_with("router-")
        || lower.starts_with("kit")
        || lower.starts_with("acc-")
        || lower.starts_with("ast-")
}

fn is_sensitive_identifier(s: &str) -> bool {
    let trimmed = s.trim();
    looks_like_mac(trimmed)
        || looks_like_ipv4(trimmed)
        || looks_like_ipv6(trimmed)
        || looks_like_device_id(trimmed)
        || trimmed.contains('@')
}

fn redact_string(s: &str) -> Value {
    if is_sensitive_identifier(s) {
        Value::String("[redacted]".into())
    } else {
        Value::String(s.to_owned())
    }
}

/// Recursively redact sensitive keys and pattern-matched identifiers (in both keys and values)
/// from any JSON value.
pub fn redact_value(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut out = Map::new();
            let mut redacted_idx = 1usize;
            for (k, v) in map {
                if is_sensitive_key(k) {
                    continue;
                }
                let out_key = if is_sensitive_identifier(k) {
                    let key = format!("[redacted-{redacted_idx}]");
                    redacted_idx += 1;
                    key
                } else {
                    k.clone()
                };
                out.insert(out_key, redact_value(v));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_value).collect()),
        Value::String(s) => redact_string(s),
        other => other.clone(),
    }
}

/// Build the previewable, redacted debug JSON snapshot from data already in memory.
pub fn build_debug_json(
    dish_status: &Value,
    dish_config: Option<&DishConfigState>,
    router_status: Option<&Value>,
    dish_alerts_active: &[String],
    client_count: Option<usize>,
) -> String {
    let mut root = Map::new();
    root.insert("app".into(), json!("Uplook"));
    root.insert("version".into(), json!(env!("CARGO_PKG_VERSION")));
    root.insert(
        "note".into(),
        json!("Redacted snapshot of in-memory data. Login, account details, address, GPS, IDs, serial numbers, MAC/IP addresses, WiFi names, passwords, and device names are removed."),
    );

    if dish_status.is_object() {
        root.insert("dishStatus".into(), redact_value(dish_status));
    }
    if let Some(cfg) = dish_config {
        root.insert(
            "dishConfig".into(),
            json!({
                "snowMeltMode": cfg.snow_melt_mode,
                "powerSaveMode": cfg.power_save_mode,
                "powerSaveStartMinutes": cfg.power_save_start_minutes,
                "powerSaveDurationMinutes": cfg.power_save_duration_minutes,
                "swupdateRebootHour": cfg.swupdate_reboot_hour,
                "swupdateThreeDayDeferralEnabled": cfg.swupdate_three_day_deferral_enabled,
            }),
        );
    }
    if let Some(rs) = router_status.filter(|v| v.is_object()) {
        root.insert("routerStatus".into(), redact_value(rs));
    }
    root.insert("activeDishAlerts".into(), json!(dish_alerts_active));
    if let Some(n) = client_count {
        root.insert("connectedDeviceCount".into(), json!(n));
    }

    serde_json::to_string_pretty(&Value::Object(root)).unwrap_or_else(|_| "{}".into())
}
