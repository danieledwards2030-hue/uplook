//! How fast each device is moving data, and how its per-minute rows are kept.

use crate::number::{self, mean, round};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// The router refreshes its byte counters this often, whenever it is asked.
pub const RATE_WINDOW_MS: f64 = 1_005.0;
const IDLE_AFTER_MS: f64 = 2.0 * RATE_WINDOW_MS;
const MAX_POLL_GAP_MS: f64 = 15_000.0;

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ByteCounters {
    pub rx_bytes: f64,
    pub tx_bytes: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rates {
    pub down_mbps: f64,
    pub up_mbps: f64,
}

#[derive(Debug, Clone)]
struct Tracked {
    counters: ByteCounters,
    polled_at_ms: f64,
    changed_at_ms: f64,
    latest: Option<Rates>,
}

/// Turns byte counters into rates, allowing for how the router refreshes them.
#[derive(Debug, Clone, Default)]
pub struct ThroughputTracker {
    devices: HashMap<String, Tracked>,
}

impl ThroughputTracker {
    /// `fallback` is the router's own average, used until two polls can be compared.
    pub fn rates(
        &mut self,
        mac_address: &str,
        counters: Option<ByteCounters>,
        at_ms: f64,
        fallback: Rates,
    ) -> Rates {
        let Some(counters) = counters else {
            return fallback;
        };
        let continued = self.devices.get_mut(mac_address).filter(|held| {
            counters.rx_bytes >= held.counters.rx_bytes
                && counters.tx_bytes >= held.counters.tx_bytes
                && at_ms - held.polled_at_ms <= MAX_POLL_GAP_MS
        });
        let Some(held) = continued else {
            let seen = Tracked {
                counters,
                polled_at_ms: at_ms,
                changed_at_ms: at_ms,
                latest: None,
            };
            self.devices.insert(mac_address.to_owned(), seen);
            return fallback;
        };
        if counters != held.counters {
            let refreshes = round((at_ms - held.polled_at_ms) / RATE_WINDOW_MS).max(1.0);
            let seconds = refreshes * RATE_WINDOW_MS / 1000.0;
            let mbps = |bytes: f64| bytes * 8.0 / 1_000_000.0 / seconds;
            held.latest = Some(Rates {
                down_mbps: mbps(counters.rx_bytes - held.counters.rx_bytes),
                up_mbps: mbps(counters.tx_bytes - held.counters.tx_bytes),
            });
            held.changed_at_ms = at_ms;
        } else if at_ms - held.changed_at_ms >= IDLE_AFTER_MS {
            held.latest = Some(Rates::default());
        }
        held.counters = counters;
        held.polled_at_ms = at_ms;
        held.latest.unwrap_or(fallback)
    }

    /// Forgets every device but these.
    pub fn retain(&mut self, mac_addresses: &HashSet<String>) {
        self.devices.retain(|mac, _| mac_addresses.contains(mac));
    }
}

/// The router's own average rate for a client, the shorter one if it has it.
pub fn throughput_mbps(stats: &Value) -> f64 {
    ["throughputMbpsLast15sAvg", "throughputMbpsLast1mAvg"]
        .iter()
        .map(|name| number::read(stats.get(*name)))
        .find(|mbps| mbps.is_finite())
        .unwrap_or(0.0)
}

/// Whether the router is counting this client's bytes at all.
pub fn client_has_counters(client: &Value) -> bool {
    client["rxStatsValid"] == true
        || client["txStatsValid"] == true
        || client["rxStats"].get("bytes").is_some()
        || client["txStats"].get("bytes").is_some()
}

/// What a device's usage is filed under: its id, or its address if it has none.
pub fn usage_key(client_id: Option<u64>, mac_address: Option<&str>) -> String {
    client_id.map_or_else(
        || mac_address.unwrap_or_default().to_owned(),
        |id| id.to_string(),
    )
}

/// One device's minute, averaged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientMinute {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub mac_address: String,
    pub minute: i64,
    pub down_mbps: f64,
    pub up_mbps: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub down_peak_mbps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up_peak_mbps: Option<f64>,
}

/// Merges rows that name the same device and minute, as two do once a device that
/// changed its id is recognised as one.
pub fn fold_minute_collisions(rows: &[ClientMinute]) -> Vec<ClientMinute> {
    let mut groups: IndexMap<(&Option<String>, i64), Vec<&ClientMinute>> = IndexMap::new();
    for row in rows {
        groups.entry((&row.key, row.minute)).or_default().push(row);
    }
    let merge = |group: &Vec<&ClientMinute>| {
        let mut merged = group.last().copied()?.clone();
        if group.len() > 1 {
            let average = |pick: fn(&ClientMinute) -> f64| {
                let mean = mean(group.iter().map(|row| pick(row))).unwrap_or(0.0);
                round(mean * 1000.0) / 1000.0
            };
            let peak = |pick: fn(&ClientMinute) -> Option<f64>| {
                group.iter().filter_map(|row| pick(row)).reduce(f64::max)
            };
            merged.down_mbps = average(|row| row.down_mbps);
            merged.up_mbps = average(|row| row.up_mbps);
            merged.down_peak_mbps = peak(|row| row.down_peak_mbps);
            merged.up_peak_mbps = peak(|row| row.up_peak_mbps);
        }
        Some(merged)
    };
    let mut out: Vec<_> = groups.values().filter_map(merge).collect();
    out.sort_by_key(|row| row.minute);
    out
}
