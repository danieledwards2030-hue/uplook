//! Each device's data use, counted from the router's own counters.
//!
//! Those counters restart whenever a device reconnects, and a device can come back
//! under another id or address, so this keeps its own running totals and follows each
//! device from one identity to the next.

use crate::client_rates::{ByteCounters, usage_key};
use crate::data_meter::MeterReading;
use crate::local_time::{add_months, instant_ms, month_number, month_start};
use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const VERSION: u32 = 4;
/// Longer than this between polls, and what was moved meanwhile is not known.
pub const DEFAULT_MAX_GAP_MS: f64 = 15_000.0;
const MERGE_IDLE_AFTER_MS: f64 = 10.0 * 60_000.0;
/// 2.5 Gbps. A restarted counter that claims more than the time allows is a glitch.
const MAX_BYTES_PER_MS: f64 = 312_500.0;
pub const MONTHS_KEPT: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonthTotal {
    pub period_month: i64,
    pub rx_bytes: f64,
    pub tx_bytes: f64,
}

/// One device's counting, as it is stored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TotalState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<u64>,
    pub mac_address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captive_client_id: Option<String>,
    pub lifetime_rx: f64,
    pub lifetime_tx: f64,
    /// The lifetime figures when this month began.
    pub month_anchor_rx: f64,
    pub month_anchor_tx: f64,
    pub since_ms: f64,
    pub last_seen_ms: f64,
    pub period_month: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub months: Option<Vec<MonthTotal>>,
    pub prev_rx: f64,
    pub prev_tx: f64,
    pub last_poll_ms: f64,
    /// This app's own traffic, yet to be taken off the counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_traffic_debt_rx: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_traffic_debt_tx: Option<f64>,
    /// The router's counters with that traffic taken off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corrected_rx: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corrected_tx: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub version: u32,
    pub totals: Vec<TotalState>,
    pub shared_macs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aliases: Option<Vec<(String, String)>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_merged: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected_pairs: Option<Vec<(String, String)>>,
}

impl Snapshot {
    /// Reads a stored snapshot, bringing version 3 up to date. None is a file this
    /// does not know. An error is a damaged one, which should be kept, not replaced.
    pub fn migrate(mut stored: Value) -> Result<Option<Self>, serde_json::Error> {
        let version = stored["version"].as_u64();
        let Some(totals) = stored.get_mut("totals").and_then(Value::as_array_mut) else {
            return Ok(None);
        };
        match version {
            Some(4) => {}
            Some(3) => {
                for total in totals.iter_mut().filter_map(Value::as_object_mut) {
                    for (old, new) in [("rxBytes", "lifetimeRx"), ("txBytes", "lifetimeTx")] {
                        if let Some(bytes) = total.shift_remove(old) {
                            total.insert(new.into(), bytes);
                        }
                    }
                    total.insert("monthAnchorRx".into(), 0.into());
                    total.insert("monthAnchorTx".into(), 0.into());
                }
                stored["version"] = VERSION.into();
                if let Some(fields) = stored.as_object_mut() {
                    fields.shift_remove("userMerged");
                }
            }
            _ => return Ok(None),
        }
        serde_json::from_value(stored).map(Some)
    }
}

/// One device's use this month, for showing.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientTotal {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_id: Option<u64>,
    pub mac_address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip_address: Option<String>,
    pub rx_bytes: f64,
    pub tx_bytes: f64,
    pub since_ms: f64,
    pub last_seen_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub months: Option<Vec<MonthTotal>>,
}

/// Two entries that look like one device, for the person to decide on.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeCandidate {
    pub from_key: String,
    pub to_key: String,
    pub reason: &'static str,
    pub detail: String,
    /// False where the older one's use was in another month.
    pub folds_bytes: bool,
    pub result_rx_bytes: f64,
    pub result_tx_bytes: f64,
}

/// A device as a poll reports it.
#[derive(Debug, Clone, Default)]
pub struct Observation<'a> {
    pub client_id: Option<u64>,
    pub mac_address: &'a str,
    pub counters: ByteCounters,
    pub at_ms: f64,
    pub name: Option<&'a str>,
    pub captive_client_id: Option<&'a str>,
    /// Received and sent by this app itself since the last poll.
    pub self_traffic: Option<(f64, f64)>,
    pub ip_address: Option<&'a str>,
}

impl TotalState {
    fn new(client_id: Option<u64>, mac_address: &str, name: Option<&str>, at_ms: f64) -> Self {
        Self {
            client_id,
            mac_address: mac_address.to_owned(),
            name: name.map(str::to_owned),
            ip_address: None,
            captive_client_id: None,
            lifetime_rx: 0.0,
            lifetime_tx: 0.0,
            month_anchor_rx: 0.0,
            month_anchor_tx: 0.0,
            since_ms: month_start_ms(at_ms),
            last_seen_ms: at_ms,
            period_month: month_number(at_ms as i64),
            months: None,
            prev_rx: 0.0,
            prev_tx: 0.0,
            last_poll_ms: 0.0,
            self_traffic_debt_rx: None,
            self_traffic_debt_tx: None,
            corrected_rx: None,
            corrected_tx: None,
        }
    }

    fn key(&self) -> String {
        usage_key(self.client_id, Some(&self.mac_address))
    }

    fn monthly_rx(&self) -> f64 {
        (self.lifetime_rx - self.month_anchor_rx).max(0.0)
    }

    fn monthly_tx(&self) -> f64 {
        (self.lifetime_tx - self.month_anchor_tx).max(0.0)
    }

    fn anchor_month(&mut self) {
        self.month_anchor_rx = self.lifetime_rx;
        self.month_anchor_tx = self.lifetime_tx;
    }

    fn close_month(&mut self, month: i64, at_ms: f64) {
        let closed = MonthTotal {
            period_month: self.period_month,
            rx_bytes: self.monthly_rx(),
            tx_bytes: self.monthly_tx(),
        };
        if closed.rx_bytes > 0.0 || closed.tx_bytes > 0.0 {
            let months = self.months.get_or_insert_default();
            months.push(closed);
            keep_latest(months);
        }
        self.anchor_month();
        self.period_month = month;
        self.since_ms = month_start_ms(at_ms);
    }

    /// Takes the counters as they stand, without counting what led up to them.
    fn rebase(&mut self, counters: ByteCounters) {
        self.self_traffic_debt_rx = Some(0.0);
        self.self_traffic_debt_tx = Some(0.0);
        self.corrected_rx = Some(counters.rx_bytes);
        self.corrected_tx = Some(counters.tx_bytes);
    }

    fn count(&mut self, counters: ByteCounters, elapsed_ms: f64) {
        let ceiling = elapsed_ms * MAX_BYTES_PER_MS;
        self.lifetime_rx += count_one(
            counters.rx_bytes,
            self.prev_rx,
            ceiling,
            &mut self.self_traffic_debt_rx,
            &mut self.corrected_rx,
        );
        self.lifetime_tx += count_one(
            counters.tx_bytes,
            self.prev_tx,
            ceiling,
            &mut self.self_traffic_debt_tx,
            &mut self.corrected_tx,
        );
    }

    fn total(&self) -> ClientTotal {
        ClientTotal {
            client_id: self.client_id,
            mac_address: self.mac_address.clone(),
            name: self.name.clone(),
            ip_address: self.ip_address.clone(),
            rx_bytes: self.monthly_rx(),
            tx_bytes: self.monthly_tx(),
            since_ms: self.since_ms,
            last_seen_ms: self.last_seen_ms,
            months: self.months.clone(),
        }
    }
}

/// What one counter adds, less this app's own traffic.
fn count_one(
    counter: f64,
    previous: f64,
    ceiling: f64,
    debt: &mut Option<f64>,
    corrected: &mut Option<f64>,
) -> f64 {
    let restarted = counter < previous;
    let advance = match restarted {
        false => counter - previous,
        true if counter <= ceiling => counter,
        true => 0.0,
    };
    let owed = debt.unwrap_or(0.0);
    let spent = owed.min(advance);
    *debt = Some(owed - spent);
    let counted = advance - spent;
    let before = if restarted {
        0.0
    } else {
        corrected.unwrap_or(counter)
    };
    *corrected = Some(before + counted);
    counted
}

fn month_start_ms(at_ms: f64) -> f64 {
    instant_ms(month_start(at_ms as i64)) as f64
}

fn keep_latest(months: &mut Vec<MonthTotal>) {
    months.drain(..months.len().saturating_sub(MONTHS_KEPT));
}

fn pair(a: String, b: String) -> (String, String) {
    if a < b { (a, b) } else { (b, a) }
}

fn trimmed_name(state: &TotalState) -> Option<&str> {
    state
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

pub struct ClientTotals {
    max_gap_ms: f64,
    states: IndexMap<String, TotalState>,
    /// Addresses two devices were seen using at once, which so identify neither.
    shared_macs: IndexSet<String>,
    /// Keys devices used to go by, and what each became.
    aliases: IndexMap<String, String>,
    user_merged: IndexSet<String>,
    rejected_pairs: IndexMap<(String, String), (String, String)>,
}

impl Default for ClientTotals {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_GAP_MS)
    }
}

impl ClientTotals {
    pub fn new(max_gap_ms: f64) -> Self {
        Self {
            max_gap_ms,
            states: IndexMap::new(),
            shared_macs: IndexSet::new(),
            aliases: IndexMap::new(),
            user_merged: IndexSet::new(),
            rejected_pairs: IndexMap::new(),
        }
    }

    pub fn load(&mut self, snapshot: Snapshot) {
        let rejected = snapshot.rejected_pairs.unwrap_or_default().into_iter();
        *self = Self {
            max_gap_ms: self.max_gap_ms,
            states: snapshot
                .totals
                .into_iter()
                .map(|state| (state.key(), state))
                .collect(),
            shared_macs: snapshot.shared_macs.into_iter().collect(),
            aliases: snapshot.aliases.unwrap_or_default().into_iter().collect(),
            user_merged: snapshot
                .user_merged
                .unwrap_or_default()
                .into_iter()
                .collect(),
            rejected_pairs: rejected
                .map(|(a, b)| (pair(a.clone(), b.clone()), (a, b)))
                .collect(),
        };
    }

    pub fn snapshot(&self) -> Snapshot {
        let aliases = self.aliases.iter();
        Snapshot {
            version: VERSION,
            totals: self.states.values().cloned().collect(),
            shared_macs: self.shared_macs.iter().cloned().collect(),
            aliases: Some(aliases.map(|(a, b)| (a.clone(), b.clone())).collect()),
            user_merged: Some(self.user_merged.iter().cloned().collect()),
            rejected_pairs: Some(self.rejected_pairs.values().cloned().collect()),
        }
    }

    /// Where a device's use is kept: under its own key unless the person merged it.
    fn storage_key(&self, client_id: Option<u64>, mac_address: &str) -> String {
        let raw = usage_key(client_id, Some(mac_address));
        if self.user_merged.contains(&raw) {
            self.resolve_key(&raw)
        } else {
            raw
        }
    }

    pub fn corrected_counters(
        &self,
        client_id: Option<u64>,
        mac_address: &str,
    ) -> Option<ByteCounters> {
        let state = self.states.get(&self.storage_key(client_id, mac_address))?;
        Some(ByteCounters {
            rx_bytes: state.corrected_rx?,
            tx_bytes: state.corrected_tx?,
        })
    }

    pub fn has_mac(&self, mac_address: &str) -> bool {
        self.states
            .values()
            .any(|state| state.mac_address == mac_address)
    }

    /// Carries in a total counted before this existed.
    pub fn seed(
        &mut self,
        mac_address: &str,
        counters: ByteCounters,
        at_ms: f64,
        name: Option<&str>,
    ) -> bool {
        if self.has_mac(mac_address) {
            return false;
        }
        let mut state = TotalState::new(None, mac_address, name, at_ms);
        state.lifetime_rx = counters.rx_bytes;
        state.lifetime_tx = counters.tx_bytes;
        self.states.insert(state.key(), state);
        true
    }

    /// The device an old address-only record belongs to, if only one can.
    pub fn resolve_legacy_mac(&self, mac_address: &str) -> Option<String> {
        if self.shared_macs.contains(mac_address) {
            return None;
        }
        let mut found = self
            .states
            .values()
            .filter(|state| state.mac_address == mac_address && state.client_id.is_some());
        let only = found.next()?;
        found.next().is_none().then(|| only.key())
    }

    /// Call before observing a poll's devices, with all of them. Returns their keys.
    pub fn note_poll<'a>(
        &mut self,
        entries: impl IntoIterator<Item = (Option<u64>, &'a str)>,
    ) -> IndexSet<String> {
        let mut live = IndexSet::new();
        let mut times_seen: IndexMap<&str, u32> = IndexMap::new();
        for (client_id, mac) in entries {
            live.insert(usage_key(client_id, Some(mac)));
            *times_seen.entry(mac).or_default() += 1;
        }
        for (mac, _) in times_seen.into_iter().filter(|(_, times)| *times > 1) {
            if self.shared_macs.insert(mac.to_owned()) {
                self.states.shift_remove(mac);
            }
        }
        live
    }

    pub fn observe(&mut self, seen: &Observation, live: &IndexSet<String>) {
        let key = self.storage_key(seen.client_id, seen.mac_address);
        if !self.states.contains_key(&key) {
            self.adopt_or_create(seen, live, &key);
        }
        let max_gap_ms = self.max_gap_ms;
        let Some(state) = self.states.get_mut(&key) else {
            return;
        };
        let counters = seen.counters;
        let given = |text: Option<&str>| text.filter(|text| !text.is_empty()).map(str::to_owned);
        if let Some(captive) = given(seen.captive_client_id) {
            state.captive_client_id = Some(captive);
        }
        let (received, sent) = seen.self_traffic.unwrap_or_default();
        *state.self_traffic_debt_rx.get_or_insert(0.0) += received;
        *state.self_traffic_debt_tx.get_or_insert(0.0) += sent;

        let month = month_number(seen.at_ms as i64);
        let elapsed_ms = seen.at_ms - state.last_poll_ms;
        if month != state.period_month {
            state.close_month(month, seen.at_ms);
            state.rebase(counters);
        } else if state.last_poll_ms != 0.0 && elapsed_ms <= max_gap_ms {
            state.count(counters, elapsed_ms);
        } else {
            state.rebase(counters);
        }
        state.prev_rx = counters.rx_bytes;
        state.prev_tx = counters.tx_bytes;
        state.last_poll_ms = seen.at_ms;
        state.last_seen_ms = seen.at_ms;
        if let Some(name) = given(seen.name) {
            state.name = Some(name);
        }
        if let Some(address) = given(seen.ip_address) {
            state.ip_address = Some(address);
        }
    }

    /// The one entry not on the network now that matches, if there is only one.
    fn orphan(
        &self,
        key: &str,
        live: &IndexSet<String>,
        matches: impl Fn(&TotalState) -> bool,
    ) -> Option<String> {
        let mut found = self
            .states
            .iter()
            .filter(|(_, state)| matches(state) && state.key() != key);
        let (held_under, state) = found.next()?;
        let only = found.next().is_none() && !live.contains(&state.key());
        only.then(|| held_under.clone())
    }

    /// A device not seen before may be one that has changed its id or address.
    fn adopt_or_create(&mut self, seen: &Observation, live: &IndexSet<String>, key: &str) {
        let captive = seen.captive_client_id.filter(|id| !id.is_empty());
        let by_captive = captive.and_then(|id| {
            self.orphan(key, live, |state| {
                state.captive_client_id.as_deref() == Some(id)
            })
        });
        let known_by_mac = seen.client_id.is_some() && !self.shared_macs.contains(seen.mac_address);
        let orphan = by_captive.or_else(|| {
            known_by_mac
                .then(|| self.orphan(key, live, |state| state.mac_address == seen.mac_address))?
        });
        let adopted = orphan.and_then(|held| Some((self.states.shift_remove(&held)?, held)));
        let Some((mut state, held_under)) = adopted else {
            let fresh = TotalState::new(seen.client_id, seen.mac_address, seen.name, seen.at_ms);
            self.states.insert(key.to_owned(), fresh);
            return;
        };
        let previous = state.key();
        state.client_id = seen.client_id;
        state.mac_address = seen.mac_address.to_owned();
        state.last_poll_ms = 0.0;
        self.states.insert(key.to_owned(), state);
        self.redirect(&previous, key);
        // After a merge it can be filed under a key that is not its own, which saved
        // limits may name.
        if held_under != previous {
            self.redirect(&held_under, key);
        }
    }

    fn redirect(&mut self, from: &str, to: &str) {
        for target in self.aliases.values_mut().filter(|target| *target == from) {
            *target = to.to_owned();
        }
        self.aliases.insert(from.to_owned(), to.to_owned());
    }

    /// Starts this month's count again from now.
    pub fn reset(&mut self, client_key: &str, at_ms: f64) -> bool {
        let Some(state) = self.states.get_mut(client_key) else {
            return false;
        };
        state.anchor_month();
        state.since_ms = at_ms;
        true
    }

    pub fn remove(&mut self, client_key: &str) -> bool {
        self.states.shift_remove(client_key).is_some()
    }

    pub fn clear(&mut self) {
        self.states.clear();
    }

    /// What a key a device once had has become.
    pub fn resolve_key(&self, client_key: &str) -> String {
        let mut key = client_key;
        // Bounded, in case a damaged file holds a loop.
        for _ in 0..32 {
            match self.aliases.get(key) {
                Some(next) if next != key => key = next,
                _ => break,
            }
        }
        key.to_owned()
    }

    fn present_key(&self, key: &str) -> String {
        if self.states.contains_key(key) {
            key.to_owned()
        } else {
            self.resolve_key(key)
        }
    }

    /// Folds one device's use into another's, for good.
    pub fn merge(&mut self, from_key: &str, to_key: &str) -> bool {
        let (from, to) = (self.present_key(from_key), self.present_key(to_key));
        if from == to || !self.states.contains_key(&to) {
            return false;
        }
        let Some(source) = self.states.get(&from).cloned() else {
            return false;
        };
        let merged = pair(from.clone(), to.clone());
        let mut rejected = std::mem::take(&mut self.rejected_pairs);
        rejected.retain(|_, (a, b)| pair(self.resolve_key(a), self.resolve_key(b)) != merged);
        self.rejected_pairs = rejected;
        self.states.shift_remove(&from);
        let Some(survivor) = self.states.get_mut(&to) else {
            return false;
        };
        survivor.lifetime_rx += source.lifetime_rx;
        survivor.lifetime_tx += source.lifetime_tx;
        if source.period_month == survivor.period_month {
            survivor.month_anchor_rx += source.month_anchor_rx;
            survivor.month_anchor_tx += source.month_anchor_tx;
            survivor.since_ms = survivor.since_ms.min(source.since_ms);
        } else {
            // Its use belongs to another month, so none of it counts in this one.
            survivor.month_anchor_rx += source.lifetime_rx;
            survivor.month_anchor_tx += source.lifetime_tx;
        }
        let mut months: Vec<MonthTotal> = Vec::new();
        let held = survivor.months.iter().chain(&source.months).flatten();
        for month in held {
            match months
                .iter_mut()
                .find(|sum| sum.period_month == month.period_month)
            {
                Some(sum) => {
                    sum.rx_bytes += month.rx_bytes;
                    sum.tx_bytes += month.tx_bytes;
                }
                None => months.push(*month),
            }
        }
        if !months.is_empty() {
            months.sort_by_key(|month| month.period_month);
            keep_latest(&mut months);
            survivor.months = Some(months);
        }
        survivor.last_seen_ms = survivor.last_seen_ms.max(source.last_seen_ms);
        survivor.name = survivor.name.take().or(source.name);
        survivor.last_poll_ms = 0.0;
        self.redirect(&from, &to);
        self.user_merged.insert(from);
        true
    }

    /// Devices of the same name where one has been gone a while: ten minutes unless
    /// told otherwise.
    pub fn merge_candidates(&self, now_ms: f64, idle_after_ms: Option<f64>) -> Vec<MergeCandidate> {
        let idle_after_ms = idle_after_ms.unwrap_or(MERGE_IDLE_AFTER_MS);
        let named: Vec<_> = self
            .states
            .iter()
            .filter_map(|(key, state)| Some((key, state, trimmed_name(state)?)))
            .collect();
        let mut candidates = Vec::new();
        for &(from_key, source, source_name) in &named {
            if now_ms - source.last_seen_ms <= idle_after_ms {
                continue;
            }
            for &(to_key, target, name) in &named {
                if to_key == from_key
                    || target.last_seen_ms <= source.last_seen_ms
                    || source_name.to_lowercase() != name.to_lowercase()
                    || self.is_rejected(from_key, to_key)
                {
                    continue;
                }
                let folds_bytes = source.period_month == target.period_month;
                let folded = |bytes: f64| if folds_bytes { bytes } else { 0.0 };
                candidates.push(MergeCandidate {
                    from_key: from_key.clone(),
                    to_key: to_key.clone(),
                    reason: "name",
                    detail: name.to_owned(),
                    folds_bytes,
                    result_rx_bytes: target.monthly_rx() + folded(source.monthly_rx()),
                    result_tx_bytes: target.monthly_tx() + folded(source.monthly_tx()),
                });
            }
        }
        candidates
    }

    /// Records that two entries are different devices, so they are not offered again.
    pub fn reject_merge(&mut self, a_key: &str, b_key: &str) -> bool {
        let (a, b) = (self.resolve_key(a_key), self.resolve_key(b_key));
        if a == b || !self.states.contains_key(&a) || !self.states.contains_key(&b) {
            return false;
        }
        self.rejected_pairs
            .insert(pair(a.clone(), b.clone()), (a, b));
        true
    }

    fn is_rejected(&self, a_key: &str, b_key: &str) -> bool {
        let resolved = |a: &str, b: &str| pair(self.resolve_key(a), self.resolve_key(b));
        let wanted = resolved(a_key, b_key);
        self.rejected_pairs
            .values()
            .any(|(a, b)| resolved(a, b) == wanted)
    }

    /// Drops devices not seen in any month kept, and says how many.
    pub fn compact(&mut self, now_ms: f64) -> usize {
        let first = add_months(month_start(now_ms as i64), -(MONTHS_KEPT as i64));
        let cutoff = instant_ms(first) as f64;
        let before = self.states.len();
        self.states.retain(|_, state| state.last_seen_ms >= cutoff);
        before - self.states.len()
    }

    pub fn lifetimes(&self) -> Vec<MeterReading> {
        self.states
            .iter()
            .map(|(key, state)| MeterReading {
                client_key: key.clone(),
                lifetime_rx: state.lifetime_rx,
                lifetime_tx: state.lifetime_tx,
            })
            .collect()
    }

    pub fn resolved_aliases(&self) -> Vec<(String, String)> {
        self.aliases
            .keys()
            .map(|from| (from.clone(), self.resolve_key(from)))
            .collect()
    }

    pub fn total(&self, client_key: &str) -> Option<ClientTotal> {
        self.states.get(client_key).map(TotalState::total)
    }

    /// Every device, last seen first.
    pub fn totals(&self) -> Vec<ClientTotal> {
        let mut states: Vec<_> = self.states.values().collect();
        states.sort_by(|a, b| b.last_seen_ms.total_cmp(&a.last_seen_ms));
        states.into_iter().map(TotalState::total).collect()
    }
}
