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
    let live = totals.note_poll(devices.iter().map(|(_, id, mac)| (*id, *mac)));
    for (client, client_id, mac_address) in devices {
        // The router sometimes leaves the counters out. That is no reading, not zero.
        let bytes = |stats: &str| number(&client[stats]["bytes"]);
        let (Some(rx_bytes), Some(tx_bytes)) = (bytes("rxStats"), bytes("txStats")) else {
            continue;
        };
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
    }
    totals.compact(now_ms);
    let kept = serde_json::to_string(&totals.snapshot()).map_err(|e| e.to_string())?;
    let save = |name: &str, value: &str| store.note(name, value).map_err(|e| e.to_string());
    if store.noted(&since_note(dish)).ok().flatten().is_none() {
        save(&since_note(dish), &now_ms.to_string())?;
    }
    save(&totals_note(dish), &kept)
}
