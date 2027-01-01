//! How much data each device on a dish's router uses, by month.

use crate::store::Store;
use serde_json::Value;
use uplook_cloud::number;
use uplook_core::client_rates::ByteCounters;
use uplook_core::client_totals::{ClientTotal, ClientTotals, Observation, Snapshot};

/// The router's counters only climb while a device stays connected, so a long gap can
/// hide use but never invent it. Longer than any month, which starts afresh anyway.
const MAX_GAP_MS: f64 = 32.0 * 86_400_000.0;

fn totals_note(dish: &str) -> String {
    format!("device totals {dish}")
}

fn since_note(dish: &str) -> String {
    format!("device totals since {dish}")
}

/// What has been counted so far.
#[derive(Clone, Default)]
pub struct Usage {
    pub devices: Vec<ClientTotal>,
    /// When counting began. Use before then is missing.
    pub since_ms: Option<f64>,
}

impl Usage {
    pub fn read(store: &Store, dish: &str) -> Self {
        let mut totals = ClientTotals::new(MAX_GAP_MS);
        if let Ok(Some(kept)) = stored(store, dish) {
            totals.load(kept);
        }
        let since = store.noted(&since_note(dish)).ok().flatten();
        Self {
            devices: totals.totals(),
            since_ms: since.and_then(|text| text.parse().ok()),
        }
    }
}

/// An error is a damaged record.
fn stored(store: &Store, dish: &str) -> Result<Option<Snapshot>, String> {
    let kept = store.noted(&totals_note(dish)).map_err(|e| e.to_string())?;
    let Some(kept) = kept else { return Ok(None) };
    let kept = serde_json::from_str(&kept).map_err(|e| e.to_string())?;
    Snapshot::migrate(kept).map_err(|e| e.to_string())
}

/// Whether this entry is a device, not the router itself or a mesh node.
pub fn is_device(client: &Value) -> bool {
    matches!(client["role"].as_str(), None | Some("" | "CLIENT"))
}

fn given<'a>(client: &'a Value, field: &str) -> Option<&'a str> {
    client[field].as_str().filter(|text| !text.is_empty())
}

/// Adds one reading of the router's list. A damaged record is left as it is.
pub(crate) fn count(
    store: &Store,
    dish: &str,
    clients: &[Value],
    now_ms: f64,
) -> Result<(), String> {
    let devices: Vec<_> = clients
        .iter()
        .filter(|client| is_device(client))
        .filter_map(|client| {
            Some((
                client,
                client["clientId"].as_u64(),
                given(client, "macAddress")?,
            ))
        })
        .collect();
    if devices.is_empty() {
        return Ok(());
    }
    let mut totals = ClientTotals::new(MAX_GAP_MS);
    if let Some(kept) = stored(store, dish)? {
        totals.load(kept);
    }
    let prev_by_key: std::collections::HashMap<String, (f64, f64, f64)> = totals
        .snapshot()
        .totals
        .into_iter()
        .filter(|d| d.last_poll_ms > 0.0)
        .map(|d| {
            (
                uplook_core::client_rates::usage_key(d.client_id, Some(&d.mac_address)),
                (d.last_poll_ms, d.prev_rx, d.prev_tx),
            )
        })
        .collect();
    let mut prev_totals: std::collections::HashMap<String, (f64, f64)> = totals
        .totals()
        .into_iter()
        .map(|d| {
            (
                uplook_core::client_rates::usage_key(d.client_id, Some(&d.mac_address)),
                (d.rx_bytes, d.tx_bytes),
            )
        })
        .collect();
    let live = totals.note_poll(devices.iter().map(|(_, id, mac)| (*id, *mac)));
    let mut speed_rows = Vec::with_capacity(devices.len());
    let mut seen_keys = Vec::with_capacity(devices.len());
    for (client, client_id, mac_address) in devices {
        let client_key = uplook_core::client_rates::usage_key(client_id, Some(mac_address));
        // The router sometimes leaves the counters out. That is no reading, not zero.
        let bytes = |stats: &str| number(&client[stats]["bytes"]);
        let (Some(rx_bytes), Some(tx_bytes)) = (bytes("rxStats"), bytes("txStats")) else {
            let down = uplook_core::client_rates::throughput_mbps(&client["rxStats"]);
            let up = uplook_core::client_rates::throughput_mbps(&client["txStats"]);
            speed_rows.push((client_key, down.max(0.0), up.max(0.0)));
            continue;
        };
        let (mut down_mbps, mut up_mbps) = (
            uplook_core::client_rates::throughput_mbps(&client["rxStats"]).max(0.0),
            uplook_core::client_rates::throughput_mbps(&client["txStats"]).max(0.0),
        );
        if let Some((prev_ms, prev_rx, prev_tx)) = prev_by_key.get(&client_key) {
            let dt_s = (now_ms - prev_ms) / 1000.0;
            if (30.0..=900.0).contains(&dt_s) && rx_bytes >= *prev_rx && tx_bytes >= *prev_tx {
                down_mbps = (rx_bytes - prev_rx) * 8.0 / dt_s / 1_000_000.0;
                up_mbps = (tx_bytes - prev_tx) * 8.0 / dt_s / 1_000_000.0;
            }
        }
        speed_rows.push((client_key.clone(), down_mbps, up_mbps));
        let seen = Observation {
            client_id,
            mac_address,
            counters: ByteCounters { rx_bytes, tx_bytes },
            at_ms: now_ms,
            name: given(client, "givenName").or_else(|| given(client, "name")),
            captive_client_id: given(client, "captiveClientId"),
            self_traffic: None,
            ip_address: given(client, "ipAddress"),
        };
        totals.observe(&seen, &live);
        seen_keys.push(totals.resolve_key(&client_key));
    }
    let mut daily_deltas = Vec::new();
    for d in totals.totals() {
        let key = totals.resolve_key(&uplook_core::client_rates::usage_key(
            d.client_id,
            Some(&d.mac_address),
        ));
        if !seen_keys.contains(&key) {
            continue;
        }
        if let Some((prev_rx, prev_tx)) = prev_totals.remove(&key) {
            let drx = (d.rx_bytes - prev_rx).max(0.0);
            let dtx = (d.tx_bytes - prev_tx).max(0.0);
            if drx > 0.0 || dtx > 0.0 {
                daily_deltas.push((key, drx, dtx));
            }
        }
    }
    let daily_dates = if !daily_deltas.is_empty() {
        chrono::DateTime::from_timestamp_millis(now_ms.round() as i64).map(|utc| {
            let today = utc.with_timezone(&chrono::Local).date_naive();
            let cutoff = today - chrono::Days::new(35);
            (
                today.format("%Y-%m-%d").to_string(),
                cutoff.format("%Y-%m-%d").to_string(),
            )
        })
    } else {
        None
    };
    totals.compact(now_ms);
    let kept = serde_json::to_string(&totals.snapshot()).map_err(|e| e.to_string())?;
    let daily_arg = daily_dates
        .as_ref()
        .map(|(day, cutoff)| crate::store::ClientDailyBatch {
            day: day.as_str(),
            cutoff_day: cutoff.as_str(),
            deltas: daily_deltas.as_slice(),
        });
    store
        .record_client_usage(
            dish,
            now_ms,
            &speed_rows,
            daily_arg,
            &since_note(dish),
            &totals_note(dish),
            &kept,
        )
        .map_err(|e| e.to_string())
}
