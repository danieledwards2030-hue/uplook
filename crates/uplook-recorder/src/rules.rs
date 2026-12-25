//! Persistent network rules (data limits, countdowns, schedules), pause ownership
//! records, retry policy, and shared evaluation/execution used by both the desktop
//! app and the background recorder.

use crate::store::Store;
use crate::{notify, usage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::path::Path;
use uplook_cloud::{
    Account, CloudError, DeviceWriteOutcome, DeviceWriteRequest, LOCK_TIMEOUT, Read,
    SavedRouterConfigs, WriteHooks, execute_device_write, is_permanently_blocked,
    write_private_json,
};
use uplook_core::client_rates::usage_key;
use uplook_core::data_meter::{
    MeterCycle, MeterEvent, MeterReading, MeterRule, MeterRuleTerms, evaluate_meters,
    format_allowance, format_duration,
};
use uplook_core::device_group::DeviceGroup;
use uplook_core::device_pause::{
    DevicePause, DevicePauses, PauseAction, PauseState, clear_settled_overrides, forget_settled,
    note_pause,
};
use uplook_core::host_identity::{HostNetworkIdentity, client_is_host};
use uplook_core::schedule::Schedule;

pub const RULES_FILE: &str = "rules.json";
const RULES_LOCK_FILE: &str = "rules.lock";

/// Stop trying to pause after this many failed attempts (does NOT apply to releasing).
pub const MAX_PAUSE_ATTEMPTS: u32 = 3;
/// Exact user-facing text when pausing stops after 3 failed attempts.
pub const PAUSE_STOPPED_MESSAGE: &str = "Stopped trying to pause after 3 attempts";
/// Exact user-facing text for countdown rules.
pub fn countdown_explanation(duration_ms: f64) -> String {
    format!(
        "Pauses after {}, until you restart it",
        format_duration(duration_ms)
    )
}

/// First 3 release failures retry every 5 minutes.
pub const RELEASE_FAST_RETRY_MS: f64 = 5.0 * 60_000.0;
/// After 3 release failures, keep retrying hourly forever until released.
pub const RELEASE_SLOW_RETRY_MS: f64 = 60.0 * 60_000.0;
/// Retry delay for failed pause attempts before giving up at attempt 3.
pub const PAUSE_RETRY_MS: f64 = 5.0 * 60_000.0;

/// Compute the next release retry timestamp (5m for first 3 tries, then hourly).
pub fn next_release_retry_ms(now_ms: f64, attempts: u32) -> f64 {
    if attempts <= 3 {
        now_ms + RELEASE_FAST_RETRY_MS
    } else {
        now_ms + RELEASE_SLOW_RETRY_MS
    }
}

/// Returns true if an error means the dish/router could not be reached (does NOT count as a failed try).
pub fn is_unreachable_error(err: &CloudError) -> bool {
    match err {
        CloudError::Unreachable(_) => true,
        CloudError::Http {
            status: 502..=504, ..
        } => true,
        CloudError::Device(dev) => {
            dev.grpc_status == 14.0
                || dev.grpc_status == 4.0
                || matches!(dev.http_status, Some(502..=504))
        }
        _ => false,
    }
}

/// Returns true if a write outcome indicates the dish/router was unreachable
/// (does NOT count against pause or release attempt counters).
pub fn is_unreachable_outcome(outcome: &DeviceWriteOutcome) -> bool {
    match outcome {
        DeviceWriteOutcome::Failed { message, detail } => {
            let m = message.to_lowercase();
            let d = detail.as_deref().unwrap_or("").to_lowercase();
            m.contains("not reachable")
                || m.contains("isn't reachable")
                || m.contains("couldn't read current router settings")
                || m.contains("could not reach")
                || m.contains("timed out")
                || m.contains("waiting for a rule to finish")
                || d.contains("status 14")
                || d.contains("status 4")
                || d.contains("http 502")
                || d.contains("http 503")
                || d.contains("http 504")
        }
        _ => false,
    }
}

/// Metadata tracking who paused a device and how retries are progressing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PauseOwnership {
    pub client_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<u64>,
    #[serde(default)]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac_address: Option<String>,
    /// Rule keys that currently hold (or were about to pause) this device.
    #[serde(default)]
    pub rule_keys: Vec<String>,
    /// True if paused manually in Uplook or the Starlink app. Never auto-released.
    #[serde(default)]
    pub by_hand: bool,
    /// True if saved before sending a pause write and not yet confirmed/settled (crash recovery).
    #[serde(default)]
    pub in_doubt: bool,
    /// Failed pause attempts only (unreachable dish does not increment). Stops at 3.
    #[serde(default)]
    pub pause_attempts: u32,
    /// Failed release attempts (unreachable dish does not increment). Never stops.
    #[serde(default)]
    pub release_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_ms: Option<f64>,
    #[serde(default)]
    pub notified_pause_stopped: bool,
    #[serde(default)]
    pub notified_release_stuck: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// True when the target device is currently offline/missing from the live client list.
    #[serde(default)]
    pub waiting_reconnect: bool,
    /// True when a rule tried to release this device and failed — stays "Still paused" until released.
    #[serde(default)]
    pub still_paused: bool,
    /// True when Uplook confirmed this device is currently paused by rules.
    #[serde(default)]
    pub rule_paused: bool,
}

impl PauseOwnership {
    pub fn pause_stopped(&self) -> bool {
        self.pause_attempts >= MAX_PAUSE_ATTEMPTS
    }

    pub fn is_owned_by_rules(&self) -> bool {
        !self.by_hand && (self.rule_paused || self.in_doubt || self.still_paused)
    }
}

/// Optional human-readable metadata per rule (device label, cycle reset description).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleMeta {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac_address: Option<String>,
    #[serde(default)]
    pub enabled: bool,
}

/// Per-dish rules, groups, ownership state, and host pick synced from DevicePrefs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DishRules {
    #[serde(default)]
    pub rules: Vec<MeterRule>,
    #[serde(default)]
    pub meta: BTreeMap<String, RuleMeta>,
    #[serde(default)]
    pub groups: Vec<DeviceGroup>,
    #[serde(default)]
    pub pauses: DevicePauses,
    #[serde(default)]
    pub ownership: BTreeMap<String, PauseOwnership>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen_host_key: Option<String>,
    #[serde(default)]
    pub joined: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_eval_ms: Option<f64>,
    /// Last known live clients (for "Will apply when it reconnects" / labels).
    #[serde(default)]
    pub last_clients: Vec<Value>,
}

/// Top-level `rules.json` file shared between the app and background recorder.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RulesFile {
    #[serde(default)]
    pub dishes: BTreeMap<String, DishRules>,
}

/// Summary of a device paused by rules, shown before Sign out, turning off recording, or deleting a rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RulePausedDevice {
    pub dish_id: String,
    pub router_id: Option<String>,
    pub client_key: String,
    pub client_id: Option<u64>,
    pub label: String,
    pub mac_address: Option<String>,
}

/// Result of attempting to release devices before Sign out / turning off recording / deleting a rule.
#[derive(Debug, Clone, Default)]
pub struct ReleaseBatchResult {
    pub released: Vec<String>,
    pub still_paused: Vec<(String, String)>,
}

struct StateLock(#[allow(dead_code)] File);

fn lock_state(folder: &Path) -> Option<StateLock> {
    let _ = fs::create_dir_all(folder);
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(folder.join(RULES_LOCK_FILE)).ok()?;
    file.lock().ok().map(|()| StateLock(file))
}

/// Load `rules.json` without modifying it.
pub fn load_rules(folder: &Path) -> RulesFile {
    let path = folder.join(RULES_FILE);
    let Ok(text) = fs::read_to_string(path) else {
        return RulesFile::default();
    };
    let mut parsed: RulesFile = serde_json::from_str(&text).unwrap_or_default();
    for dish in parsed.dishes.values_mut() {
        dish.rules = dish.rules.drain(..).map(MeterRule::restored).collect();
    }
    parsed
}

/// Atomically save `rules.json` with `0600` permissions.
pub fn save_rules(folder: &Path, rules: &RulesFile) -> Result<(), String> {
    write_private_json(folder, RULES_FILE, rules).map_err(|e| e.to_string())
}

/// Read-modify-write `rules.json` under the short state lock so app and recorder never clobber each other.
pub fn update_rules<R>(folder: &Path, f: impl FnOnce(&mut RulesFile) -> R) -> Result<R, String> {
    let _lock = lock_state(folder);
    let mut file = load_rules(folder);
    let out = f(&mut file);
    save_rules(folder, &file)?;
    Ok(out)
}

/// Sync the user's "This Mac" pick, manual joins, and main router id into `rules.json`
/// so the background recorder always respects them (item 6).
pub fn sync_dish_context(
    folder: &Path,
    dish_id: &str,
    router_id: Option<&str>,
    chosen_host_key: Option<&str>,
    joined: &[(String, String)],
) -> Result<(), String> {
    update_rules(folder, |file| {
        let dish = file.dishes.entry(dish_id.to_owned()).or_default();
        dish.chosen_host_key = chosen_host_key.map(str::to_owned);
        dish.joined = joined.to_vec();
        if let Some(rid) = router_id {
            dish.router_id = Some(rid.to_owned());
        }
    })
}

/// Record that the user manually paused or unpaused a device in Uplook (item 5).
#[allow(clippy::too_many_arguments)]
pub fn note_manual_pause(
    folder: &Path,
    dish_id: &str,
    client_key: &str,
    client_id: Option<u64>,
    label: &str,
    mac_address: Option<&str>,
    paused: bool,
    now_ms: f64,
) -> Result<(), String> {
    update_rules(folder, |file| {
        let dish = file.dishes.entry(dish_id.to_owned()).or_default();
        let entry = dish
            .ownership
            .entry(client_key.to_owned())
            .or_insert_with(|| PauseOwnership {
                client_key: client_key.to_owned(),
                ..Default::default()
            });
        entry.client_id = client_id.or(entry.client_id);
        if !label.is_empty() {
            entry.label = label.to_owned();
        }
        if mac_address.is_some() {
            entry.mac_address = mac_address.map(str::to_owned);
        }
        if paused {
            // Manual pause in Uplook: never auto-released by rules!
            entry.by_hand = true;
            entry.in_doubt = false;
            entry.rule_paused = false;
            entry.still_paused = false;
            entry.pause_attempts = 0;
            entry.release_attempts = 0;
            entry.last_error = None;
            entry.notified_release_stuck = false;
        } else {
            // Manual unpause: clears hand flag, rule pause, stuck state, and marks any active
            // holding rule as overridden so it doesn't immediately re-pause what the user released.
            entry.by_hand = false;
            entry.in_doubt = false;
            entry.rule_paused = false;
            entry.still_paused = false;
            entry.rule_keys.clear();
            entry.pause_attempts = 0;
            entry.release_attempts = 0;
            entry.next_retry_ms = None;
            entry.last_error = None;
            entry.notified_pause_stopped = false;
            entry.notified_release_stuck = false;
            let held = holding_rule_keys(&dish.rules, &dish.meta, client_key);
            if !held.is_empty() {
                note_pause(
                    &mut dish.pauses,
                    DevicePause {
                        client_key: client_key.to_owned(),
                        state: PauseState::None,
                        checked_ms: Some(now_ms),
                        attempted: None,
                        error: None,
                        confirmed_ms: None,
                        overridden: Some(true),
                    },
                );
            } else {
                dish.pauses.shift_remove(client_key);
            }
        }
    })
}

/// Which enabled rules currently hold `client_key` paused.
pub fn holding_rule_keys(
    rules: &[MeterRule],
    meta: &BTreeMap<String, RuleMeta>,
    client_key: &str,
) -> Vec<String> {
    rules
        .iter()
        .filter(|r| r.client_key == client_key)
        .filter(|r| r.auto_pause)
        .filter(|r| meta.get(&r.key()).is_none_or(|m| m.enabled))
        .filter(|r| r.holds_device())
        .map(MeterRule::key)
        .collect()
}

/// Check whether a new/edited rule would pause its device immediately when saved (item 10).
pub fn would_pause_immediately(
    auto_pause: bool,
    schedule: Option<&Schedule>,
    countdown_ms: Option<f64>,
    now_ms: f64,
) -> bool {
    if !auto_pause {
        return false;
    }
    if let Some(sched) = schedule.filter(|s| s.active())
        && sched.blocked_at(now_ms as i64)
    {
        return true;
    }
    if let Some(cd) = countdown_ms
        && cd <= 0.0
    {
        return true;
    }
    false
}

/// Return the devices currently paused by rules (item 3).
/// - If `dish_filter` is `None`: all dishes (used for Sign out & turning off background recording).
/// - If `dish_filter` is `Some(d)` and `only_if_exclusively_held_by` is `Some(rk)`:
///   only devices that would be released when deleting rule `rk` (item 5!).
pub fn paused_by_rules(
    folder: &Path,
    dish_filter: Option<&str>,
    only_if_exclusively_held_by: Option<&str>,
) -> Vec<RulePausedDevice> {
    let file = load_rules(folder);
    let mut out = Vec::new();
    for (dish_id, dish) in &file.dishes {
        if let Some(filter) = dish_filter
            && dish_id != filter
        {
            continue;
        }
        for (client_key, own) in &dish.ownership {
            if !own.is_owned_by_rules() {
                continue;
            }
            if let Some(deleting_rk) = only_if_exclusively_held_by {
                // Only include this device if deleting this rule leaves NO other rule holding it.
                let other_holding = dish.rules.iter().any(|r| {
                    r.client_key == *client_key
                        && r.key() != deleting_rk
                        && r.auto_pause
                        && dish.meta.get(&r.key()).is_none_or(|m| m.enabled)
                        && r.holds_device()
                });
                let owned_here = own.rule_keys.iter().any(|k| k == deleting_rk)
                    || dish
                        .rules
                        .iter()
                        .any(|r| r.client_key == *client_key && r.key() == deleting_rk);
                if other_holding || !owned_here {
                    continue;
                }
            }
            let label = if own.label.is_empty() {
                client_key.clone()
            } else {
                own.label.clone()
            };
            out.push(RulePausedDevice {
                dish_id: dish_id.clone(),
                router_id: dish.router_id.clone(),
                client_key: client_key.clone(),
                client_id: own.client_id,
                label,
                mac_address: own.mac_address.clone(),
            });
        }
    }
    out
}

/// Add or replace a single device rule in `rules.json`.
#[allow(clippy::too_many_arguments)]
pub fn upsert_device_rule(
    folder: &Path,
    dish_id: &str,
    router_id: Option<&str>,
    client_key: &str,
    client_id: Option<u64>,
    label: &str,
    mac_address: Option<&str>,
    allocation_bytes: f64,
    auto_pause: bool,
    cycle: MeterCycle,
    countdown_ms: Option<f64>,
    schedule: Option<Schedule>,
    enabled: bool,
    lifetime_rx: f64,
    lifetime_tx: f64,
    now_ms: f64,
) -> Result<MeterRule, String> {
    update_rules(folder, |file| {
        let dish = file.dishes.entry(dish_id.to_owned()).or_default();
        if let Some(rid) = router_id {
            dish.router_id = Some(rid.to_owned());
        }
        let rk = uplook_core::data_meter::rule_key(client_key, None);
        let existing = dish.rules.iter().find(|r| r.key() == rk);
        let terms = MeterRuleTerms {
            client_key: client_key.to_owned(),
            allocation_bytes,
            auto_pause: Some(auto_pause),
            cycle,
            lifetime_rx,
            lifetime_tx,
            now_ms,
            group_id: None,
            shared_allowance: None,
            countdown_ms,
            schedule,
            charged_bytes: None,
        };
        let mut written = terms.upsert(existing);
        written.updated_ms = Some(now_ms);
        if let Some(slot) = dish.rules.iter_mut().find(|r| r.key() == rk) {
            *slot = written.clone();
        } else {
            dish.rules.push(written.clone());
        }
        dish.meta.insert(
            rk,
            RuleMeta {
                label: label.to_owned(),
                client_id,
                mac_address: mac_address.map(str::to_owned),
                enabled,
            },
        );
        // Reset pause-stopped state when user edits/saves a rule so they get a fresh attempt.
        if let Some(own) = dish.ownership.get_mut(client_key) {
            own.pause_attempts = 0;
            own.notified_pause_stopped = false;
            own.last_error = None;
            own.next_retry_ms = None;
        }
        written
    })
}

/// Restart a rule's countdown / data period now.
pub fn restart_rule(
    folder: &Path,
    dish_id: &str,
    rule_key: &str,
    now_ms: f64,
) -> Result<(), String> {
    update_rules(folder, |file| {
        let Some(dish) = file.dishes.get_mut(dish_id) else {
            return;
        };
        let mut target_ck = None;
        if let Some(rule) = dish.rules.iter_mut().find(|r| r.key() == rule_key) {
            rule.restart(now_ms);
            rule.updated_ms = Some(now_ms);
            target_ck = Some(rule.client_key.clone());
        }
        if let Some(ck) = target_ck
            && let Some(own) = dish.ownership.get_mut(&ck)
        {
            own.pause_attempts = 0;
            own.notified_pause_stopped = false;
            own.last_error = None;
            own.next_retry_ms = None;
        }
    })
}

/// Enable or disable a rule without deleting it.
pub fn set_rule_enabled(
    folder: &Path,
    dish_id: &str,
    rule_key: &str,
    enabled: bool,
) -> Result<(), String> {
    update_rules(folder, |file| {
        let Some(dish) = file.dishes.get_mut(dish_id) else {
            return;
        };
        let meta = dish.meta.entry(rule_key.to_owned()).or_default();
        meta.enabled = enabled;
        if !enabled {
            let ck = dish
                .rules
                .iter()
                .find(|r| r.key() == rule_key)
                .map(|r| r.client_key.clone());
            if let Some(ck) = ck
                && let Some(own) = dish.ownership.get_mut(&ck)
            {
                own.rule_keys.retain(|k| k != rule_key);
                own.next_retry_ms = None;
            }
        }
    })
}

/// Reset failed pause attempts so the user can retry pausing after "Stopped trying to pause after 3 attempts".
pub fn retry_rule_pause(folder: &Path, dish_id: &str, client_key: &str) -> Result<(), String> {
    update_rules(folder, |file| {
        let Some(dish) = file.dishes.get_mut(dish_id) else {
            return;
        };
        if let Some(own) = dish.ownership.get_mut(client_key) {
            own.pause_attempts = 0;
            own.notified_pause_stopped = false;
            own.last_error = None;
            own.next_retry_ms = None;
        }
    })
}

/// Delete a rule (caller should have already prompted via `paused_by_rules` for item 3).
pub fn delete_rule(folder: &Path, dish_id: &str, rule_key: &str) -> Result<(), String> {
    update_rules(folder, |file| {
        let Some(dish) = file.dishes.get_mut(dish_id) else {
            return;
        };
        let removed_ck = dish
            .rules
            .iter()
            .find(|r| r.key() == rule_key)
            .map(|r| r.client_key.clone());
        dish.rules.retain(|r| r.key() != rule_key);
        dish.meta.remove(rule_key);
        if let Some(ck) = removed_ck
            && let Some(own) = dish.ownership.get_mut(&ck)
        {
            own.rule_keys.retain(|k| k != rule_key);
        }
        forget_settled(&mut dish.pauses, &dish.rules);
    })
}

/// Joined component (transitive closure) for host-device protection.
fn joined_component(joined: &[(String, String)], seed: &str) -> HashSet<String> {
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

/// Item 6 host protection check shared by the recorder (and matching manual pause):
/// - If user picked This Mac for this dish, that counts as known even when disconnected.
/// - Protect the pick, anything auto-detected, and any record joined with either.
/// - Refuse only when there is no pick AND none is detected.
pub fn check_host_for_pause(
    live_clients: &[Value],
    target: &Value,
    target_key: &str,
    config_entry: Option<&Value>,
    chosen_host: Option<&str>,
    joined: &[(String, String)],
    auto_host: &HostNetworkIdentity,
) -> Result<(), String> {
    let mut protected = HashSet::new();
    if let Some(chosen) = chosen_host {
        protected.insert(chosen.to_owned());
    }
    let mut any_detected = false;
    for client in live_clients {
        if client_is_host(client, auto_host) {
            any_detected = true;
            protected.insert(usage_key(
                client["clientId"].as_u64(),
                client["macAddress"].as_str(),
            ));
        }
    }
    let seeds: Vec<String> = protected.iter().cloned().collect();
    for s in seeds {
        protected.extend(joined_component(joined, &s));
    }
    let is_self = protected.contains(target_key)
        || client_is_host(target, auto_host)
        || config_entry.is_some_and(|c| client_is_host(c, auto_host));
    if is_self {
        return Err(
            "Refused to pause this computer — pausing yourself would disconnect Uplook.".into(),
        );
    }
    if chosen_host.is_none() && !any_detected {
        return Err("Refused to pause — Uplook doesn't know which connected device is this computer. Pick it on Network first.".into());
    }
    Ok(())
}

/// Returns true if any rule on any dish needs local evaluation right now (schedule boundary,
/// countdown expiry, pending release, retry due, or wake-from-sleep).
pub fn any_rule_due(folder: &Path, now_ms: f64) -> bool {
    let file = load_rules(folder);
    for dish in file.dishes.values() {
        for rule in &dish.rules {
            let enabled = dish.meta.get(&rule.key()).is_none_or(|m| m.enabled);
            if !enabled {
                continue;
            }
            if rule.schedule.is_some() && now_ms >= rule.window_end_ms.unwrap_or(0.0) {
                return true;
            }
            if rule.countdown_ms.is_some()
                && rule.countdown_acted != Some(true)
                && rule.countdown_spent(now_ms)
            {
                return true;
            }
        }
        for own in dish.ownership.values() {
            if let Some(next) = own.next_retry_ms
                && now_ms >= next
            {
                return true;
            }
            if own.in_doubt {
                return true;
            }
        }
    }
    false
}

/// Evaluate rules for one dish and execute only the router writes actually owed.
///
/// - `fresh_clients`: `Some(clients)` on the 5-minute read (updates data limits & counters),
///   `None` on the 15-second schedule/countdown/retry check (item 7 — NO extra data polling!).
/// - `sleep_jumped`: true when waking from sleep (item 8 — evaluates everything immediately).
#[allow(clippy::too_many_arguments)]
pub fn evaluate_and_apply_dish(
    account: &mut Account,
    store: Option<&Store>,
    folder: &Path,
    dish_id: &str,
    router_id: &str,
    fresh_clients: Option<&[Value]>,
    now_ms: f64,
    auto_host: &HostNetworkIdentity,
    sleep_jumped: bool,
) {
    let mut file = load_rules(folder);
    let Some(dish) = file.dishes.get_mut(dish_id) else {
        return;
    };
    dish.router_id = Some(router_id.to_owned());
    let readings: Vec<MeterReading> = fresh_clients
        .into_iter()
        .flatten()
        .filter(|c| usage::is_device(c))
        .filter_map(|c| {
            let rx = uplook_cloud::number(&c["rxStats"]["bytes"])?;
            let tx = uplook_cloud::number(&c["txStats"]["bytes"])?;
            Some(MeterReading {
                client_key: usage_key(c["clientId"].as_u64(), c["macAddress"].as_str()),
                lifetime_rx: rx,
                lifetime_tx: tx,
            })
        })
        .collect();

    if let Some(clients) = fresh_clients {
        dish.last_clients = clients.to_vec();
    }

    let enabled_keys: HashSet<String> = dish
        .rules
        .iter()
        .filter(|r| dish.meta.get(&r.key()).is_none_or(|m| m.enabled))
        .map(MeterRule::key)
        .collect();

    let (updated_rules, transitions) = evaluate_meters(&dish.rules, &readings, now_ms);
    dish.rules = updated_rules;
    dish.last_eval_ms = Some(now_ms);

    // Clear overrides once no rule holds a device anymore.
    clear_settled_overrides(&mut dish.pauses, &dish.rules);

    // Notify on newly reached limits (for notify-only AND auto-pause rules).
    for tr in &transitions {
        if tr.kind != MeterEvent::Reached || !enabled_keys.contains(&tr.rule.key()) {
            continue;
        }
        let label = dish
            .meta
            .get(&tr.rule.key())
            .map(|m| m.label.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&tr.client_key);
        let title = if tr.rule.auto_pause {
            format!("{label} reached its limit")
        } else {
            format!("{label} reached its limit (notify only)")
        };
        let body = if tr.rule.allocation_bytes > 0.0 {
            format!(
                "Used {} of {}.",
                format_allowance(tr.usage_bytes),
                format_allowance(tr.rule.allocation_bytes)
            )
        } else if let Some(cd) = tr.rule.countdown_ms {
            countdown_explanation(cd)
        } else {
            "Rule triggered.".to_owned()
        };
        if let Some(store) = store {
            let key = format!("rule-reached-{dish_id}-{}-{:.0}", tr.rule.key(), tr.at_ms);
            if store.noted(&key).ok().flatten().is_none() {
                let _ = store.note(&key, "1");
                notify::rule_notice(&title, &body);
            }
        }
    }

    // Collect every client_key covered by any enabled rule or existing ownership record.
    let mut candidate_keys: HashSet<String> = dish
        .rules
        .iter()
        .filter(|r| enabled_keys.contains(&r.key()))
        .map(|r| r.client_key.clone())
        .collect();
    candidate_keys.extend(dish.ownership.keys().cloned());

    // Decide what each device needs now.
    let mut to_pause: Vec<(String, Vec<String>)> = Vec::new();
    let mut to_release: Vec<String> = Vec::new();
    let mut to_reconcile: Vec<String> = Vec::new();

    for ck in candidate_keys {
        let holding = holding_rule_keys(&dish.rules, &dish.meta, &ck);
        let overridden = dish
            .pauses
            .get(&ck)
            .is_some_and(|p| p.overridden == Some(true));
        let own = dish
            .ownership
            .entry(ck.clone())
            .or_insert_with(|| PauseOwnership {
                client_key: ck.clone(),
                ..Default::default()
            });

        // Fill in label / client_id / mac from rule metadata if missing.
        if let Some(meta) = dish
            .rules
            .iter()
            .filter(|r| r.client_key == ck)
            .find_map(|r| dish.meta.get(&r.key()))
        {
            if own.label.is_empty() && !meta.label.is_empty() {
                own.label = meta.label.clone();
            }
            if own.client_id.is_none() {
                own.client_id = meta.client_id;
            }
            if own.mac_address.is_none() {
                own.mac_address = meta.mac_address.clone();
            }
        }

        // Item 4: crash recovery — ownership was saved before sending, confirm real router state first.
        if own.in_doubt {
            to_reconcile.push(ck.clone());
            continue;
        }

        // Check if blocked by hand (never auto-release — item 5).
        if own.by_hand {
            continue;
        }

        let retry_ready = sleep_jumped || own.next_retry_ms.is_none_or(|t| now_ms >= t);

        if !holding.is_empty() && !overridden {
            // Update rule_keys so overlapping rules are tracked accurately (item 5).
            if own.rule_paused {
                own.rule_keys = holding;
                own.waiting_reconnect = false;
                continue;
            }
            if own.pause_stopped() {
                // Item 1: stopped trying to pause after 3 attempts.
                continue;
            }
            if retry_ready {
                to_pause.push((ck.clone(), holding));
            }
        } else if holding.is_empty() && (own.rule_paused || own.still_paused) {
            // Item 5: only release when ZERO rules hold this device!
            // Item 1: NEVER give up releasing — retry every 5m x 3, then hourly forever!
            if retry_ready {
                to_release.push(ck.clone());
            }
        } else if holding.is_empty() {
            own.rule_keys.clear();
            own.waiting_reconnect = false;
            own.pause_attempts = 0;
            own.notified_pause_stopped = false;
        }
    }

    let chosen_host = dish.chosen_host_key.clone();
    let joined = dish.joined.clone();
    let live_clients_snapshot = fresh_clients
        .map(<[Value]>::to_vec)
        .unwrap_or_else(|| dish.last_clients.clone());
    // Persist evaluation updates before talking to the router.
    let _ = save_rules(folder, &file);

    // 1. Crash recovery (`in_doubt` entries): read real router config first to see what actually happened.
    if !to_reconcile.is_empty() {
        let cfg_res = account.router_config(router_id);
        match cfg_res {
            Ok(cfg) => {
                let entries = cfg["clientConfigs"].as_array().cloned().unwrap_or_default();
                let _ = update_rules(folder, |f| {
                    let Some(d) = f.dishes.get_mut(dish_id) else {
                        return;
                    };
                    for ck in &to_reconcile {
                        if let Some(own) = d.ownership.get_mut(ck) {
                            let cid = own.client_id;
                            let entry = entries.iter().find(|e| {
                                cid.is_some() && e["clientId"].as_u64() == cid
                                    || own.mac_address.as_deref().is_some_and(|m| {
                                        e["macAddress"]
                                            .as_str()
                                            .is_some_and(|em| em.eq_ignore_ascii_case(m))
                                    })
                            });
                            let blocked = entry.is_some_and(is_permanently_blocked);
                            own.in_doubt = false;
                            if blocked {
                                own.rule_paused = true;
                                own.still_paused = false;
                                note_pause(
                                    &mut d.pauses,
                                    DevicePause {
                                        client_key: ck.clone(),
                                        state: PauseState::Applied,
                                        checked_ms: Some(now_ms),
                                        attempted: Some(PauseAction::Pause),
                                        error: None,
                                        confirmed_ms: Some(now_ms),
                                        overridden: None,
                                    },
                                );
                            } else {
                                own.rule_paused = false;
                                own.rule_keys.clear();
                                d.pauses.shift_remove(ck);
                            }
                        }
                    }
                });
            }
            Err(err) if is_unreachable_error(&err) => {
                // Unreachable dish: keep in_doubt and try again later without counting as failure.
            }
            Err(_) => {}
        }
    }

    let mut saved_configs = SavedRouterConfigs::load(Some(folder.to_path_buf()));

    // 2. Execute owed pauses (saves "about to pause" BEFORE sending — item 4!).
    for (ck, holding) in to_pause {
        let client = live_clients_snapshot
            .iter()
            .find(|c| usage_key(c["clientId"].as_u64(), c["macAddress"].as_str()) == ck);
        let Some(client) = client else {
            // Item 13: device is offline -> "Will apply when it reconnects".
            let _ = update_rules(folder, |f| {
                if let Some(own) = f
                    .dishes
                    .get_mut(dish_id)
                    .and_then(|d| d.ownership.get_mut(&ck))
                {
                    own.waiting_reconnect = true;
                }
            });
            continue;
        };
        let Some(client_id) = client["clientId"].as_u64() else {
            continue;
        };
        // Check if already blocked by hand in the Starlink app (item 5: never claim ownership of it!).
        if client["blocked"] == true {
            let owned = load_rules(folder)
                .dishes
                .get(dish_id)
                .and_then(|d| d.ownership.get(&ck))
                .is_some_and(PauseOwnership::is_owned_by_rules);
            if !owned {
                let _ = update_rules(folder, |f| {
                    if let Some(own) = f
                        .dishes
                        .get_mut(dish_id)
                        .and_then(|d| d.ownership.get_mut(&ck))
                    {
                        own.by_hand = true;
                        own.waiting_reconnect = false;
                    }
                });
            }
            continue;
        }

        let label = client["givenName"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| client["name"].as_str().filter(|s| !s.is_empty()))
            .unwrap_or(&ck)
            .to_owned();
        let mac = client["macAddress"].as_str().map(str::to_owned);

        struct RulePauseHooks<'a> {
            folder: &'a Path,
            dish_id: &'a str,
            client_key: &'a str,
            client_id: u64,
            label: &'a str,
            mac: Option<&'a str>,
            holding: &'a [String],
            live_clients: &'a [Value],
            target: &'a Value,
            chosen_host: Option<&'a str>,
            joined: &'a [(String, String)],
            auto_host: &'a HostNetworkIdentity,
            now_ms: f64,
        }

        impl WriteHooks for RulePauseHooks<'_> {
            fn still_valid(&self) -> Result<(), String> {
                Ok(())
            }

            fn check_host(&self, config_entry: Option<&Value>) -> Result<(), String> {
                check_host_for_pause(
                    self.live_clients,
                    self.target,
                    self.client_key,
                    config_entry,
                    self.chosen_host,
                    self.joined,
                    self.auto_host,
                )
            }

            fn before_send(&mut self) -> Result<(), String> {
                // Item 4: persist "this rule is about to pause this device" BEFORE sending!
                update_rules(self.folder, |f| {
                    let d = f.dishes.entry(self.dish_id.to_owned()).or_default();
                    let own = d
                        .ownership
                        .entry(self.client_key.to_owned())
                        .or_insert_with(|| PauseOwnership {
                            client_key: self.client_key.to_owned(),
                            ..Default::default()
                        });
                    own.client_id = Some(self.client_id);
                    own.label = self.label.to_owned();
                    own.mac_address = self.mac.map(str::to_owned);
                    own.rule_keys = self.holding.to_vec();
                    own.by_hand = false;
                    own.in_doubt = true;
                    own.waiting_reconnect = false;
                    own.last_attempt_ms = Some(self.now_ms);
                    note_pause(
                        &mut d.pauses,
                        DevicePause {
                            client_key: self.client_key.to_owned(),
                            state: PauseState::Pending,
                            checked_ms: Some(self.now_ms),
                            attempted: Some(PauseAction::Pause),
                            error: None,
                            confirmed_ms: None,
                            overridden: None,
                        },
                    );
                })
            }
        }

        let req = DeviceWriteRequest {
            dish_id,
            router_id,
            client_id,
            paused: Some(true),
            new_name: None,
            live: client,
            live_clients: &live_clients_snapshot,
            allow_missing: false,
            lock_folder: Some(folder),
            lock_timeout: LOCK_TIMEOUT,
        };
        let mut hooks = RulePauseHooks {
            folder,
            dish_id,
            client_key: &ck,
            client_id,
            label: &label,
            mac: mac.as_deref(),
            holding: &holding,
            live_clients: &live_clients_snapshot,
            target: client,
            chosen_host: chosen_host.as_deref(),
            joined: &joined,
            auto_host,
            now_ms,
        };
        let outcome = execute_device_write(account, &mut saved_configs, &req, &mut hooks);
        match outcome {
            DeviceWriteOutcome::Confirmed { .. }
            | DeviceWriteOutcome::ConfirmedWithWarning { .. } => {
                let _ = update_rules(folder, |f| {
                    if let Some(d) = f.dishes.get_mut(dish_id) {
                        if let Some(own) = d.ownership.get_mut(&ck) {
                            own.in_doubt = false;
                            own.rule_paused = true;
                            own.still_paused = false;
                            own.pause_attempts = 0;
                            own.release_attempts = 0;
                            own.next_retry_ms = None;
                            own.last_error = None;
                            own.notified_pause_stopped = false;
                            own.waiting_reconnect = false;
                        }
                        note_pause(
                            &mut d.pauses,
                            DevicePause {
                                client_key: ck.clone(),
                                state: PauseState::Applied,
                                checked_ms: Some(now_ms),
                                attempted: Some(PauseAction::Pause),
                                error: None,
                                confirmed_ms: Some(now_ms),
                                overridden: None,
                            },
                        );
                    }
                });
            }
            ref other if is_unreachable_outcome(other) => {
                // Item 2: unreachable dish does NOT count as a failed try!
                let _ = update_rules(folder, |f| {
                    if let Some(own) = f
                        .dishes
                        .get_mut(dish_id)
                        .and_then(|d| d.ownership.get_mut(&ck))
                    {
                        own.last_attempt_ms = Some(now_ms);
                        own.next_retry_ms = Some(now_ms + PAUSE_RETRY_MS);
                    }
                });
            }
            other => {
                let err_msg = match other {
                    DeviceWriteOutcome::Failed { message, .. }
                    | DeviceWriteOutcome::NoEffect { message }
                    | DeviceWriteOutcome::NeedsConfirmMissing { message, .. } => message,
                    DeviceWriteOutcome::SignedOut => "Your Starlink login expired.".into(),
                    _ => "Couldn't pause device.".into(),
                };
                let mut should_notify = false;
                let _ = update_rules(folder, |f| {
                    if let Some(d) = f.dishes.get_mut(dish_id) {
                        if let Some(own) = d.ownership.get_mut(&ck) {
                            own.in_doubt = false;
                            own.pause_attempts = own.pause_attempts.saturating_add(1);
                            own.last_attempt_ms = Some(now_ms);
                            if own.pause_attempts >= MAX_PAUSE_ATTEMPTS {
                                own.last_error = Some(PAUSE_STOPPED_MESSAGE.to_owned());
                                own.next_retry_ms = None;
                                if !own.notified_pause_stopped {
                                    own.notified_pause_stopped = true;
                                    should_notify = true;
                                }
                            } else {
                                own.last_error = Some(err_msg.clone());
                                own.next_retry_ms = Some(now_ms + PAUSE_RETRY_MS);
                            }
                        }
                        note_pause(
                            &mut d.pauses,
                            DevicePause {
                                client_key: ck.clone(),
                                state: PauseState::Failed,
                                checked_ms: Some(now_ms),
                                attempted: Some(PauseAction::Pause),
                                error: Some(err_msg.clone()),
                                confirmed_ms: None,
                                overridden: None,
                            },
                        );
                    }
                });
                if should_notify {
                    notify::rule_notice(&format!("{label}: {PAUSE_STOPPED_MESSAGE}"), &err_msg);
                }
            }
        }
    }

    // 3. Execute owed releases (item 1: NEVER stops retrying! 5m x 3, then hourly forever!
    // Always reads real state first!).
    for ck in to_release {
        let own = load_rules(folder)
            .dishes
            .get(dish_id)
            .and_then(|d| d.ownership.get(&ck))
            .cloned();
        let Some(own) = own else { continue };
        let Some(client_id) = own.client_id else {
            continue;
        };
        let label = if own.label.is_empty() {
            ck.clone()
        } else {
            own.label.clone()
        };

        // Always read real router state first before releasing (item 1).
        let before = match account.router_config(router_id) {
            Ok(cfg) => cfg,
            Err(err) if is_unreachable_error(&err) => {
                // Item 2: unreachable dish does NOT count as a failed try!
                let _ = update_rules(folder, |f| {
                    if let Some(o) = f
                        .dishes
                        .get_mut(dish_id)
                        .and_then(|d| d.ownership.get_mut(&ck))
                    {
                        o.last_attempt_ms = Some(now_ms);
                        o.next_retry_ms = Some(now_ms + RELEASE_FAST_RETRY_MS);
                    }
                });
                continue;
            }
            Err(err) => {
                let mut should_notify = false;
                let _ = update_rules(folder, |f| {
                    if let Some(o) = f
                        .dishes
                        .get_mut(dish_id)
                        .and_then(|d| d.ownership.get_mut(&ck))
                    {
                        o.release_attempts = o.release_attempts.saturating_add(1);
                        o.still_paused = true;
                        o.last_attempt_ms = Some(now_ms);
                        o.next_retry_ms = Some(next_release_retry_ms(now_ms, o.release_attempts));
                        o.last_error = Some(err.to_string());
                        if !o.notified_release_stuck {
                            o.notified_release_stuck = true;
                            should_notify = true;
                        }
                    }
                });
                if should_notify {
                    notify::rule_notice(
                        &format!("{label} is still paused"),
                        "Uplook couldn't reach your router to release it and will keep trying.",
                    );
                }
                continue;
            }
        };

        let entries = before["clientConfigs"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let entry = entries
            .iter()
            .find(|e| e["clientId"].as_u64() == Some(client_id));
        if entry.is_none_or(|e| !is_permanently_blocked(e)) {
            // Already unblocked on the router! Mark released cleanly with zero extra writes.
            let _ = update_rules(folder, |f| {
                if let Some(d) = f.dishes.get_mut(dish_id) {
                    if let Some(o) = d.ownership.get_mut(&ck) {
                        o.rule_paused = false;
                        o.still_paused = false;
                        o.in_doubt = false;
                        o.rule_keys.clear();
                        o.release_attempts = 0;
                        o.next_retry_ms = None;
                        o.last_error = None;
                        o.notified_release_stuck = false;
                    }
                    d.pauses.shift_remove(&ck);
                }
            });
            continue;
        }

        let live_stub = live_clients_snapshot
            .iter()
            .find(|c| c["clientId"].as_u64() == Some(client_id))
            .cloned()
            .unwrap_or_else(|| entry.cloned().unwrap_or(Value::Null));

        struct ReleaseHooks;
        impl WriteHooks for ReleaseHooks {
            fn still_valid(&self) -> Result<(), String> {
                Ok(())
            }
            fn check_host(&self, _: Option<&Value>) -> Result<(), String> {
                Ok(())
            }
        }

        let req = DeviceWriteRequest {
            dish_id,
            router_id,
            client_id,
            paused: Some(false),
            new_name: None,
            live: &live_stub,
            live_clients: &live_clients_snapshot,
            allow_missing: false,
            lock_folder: Some(folder),
            lock_timeout: LOCK_TIMEOUT,
        };
        let mut hooks = ReleaseHooks;
        let outcome = execute_device_write(account, &mut saved_configs, &req, &mut hooks);
        match outcome {
            DeviceWriteOutcome::Confirmed { .. }
            | DeviceWriteOutcome::ConfirmedWithWarning { .. } => {
                let _ = update_rules(folder, |f| {
                    if let Some(d) = f.dishes.get_mut(dish_id) {
                        if let Some(o) = d.ownership.get_mut(&ck) {
                            o.rule_paused = false;
                            o.still_paused = false;
                            o.in_doubt = false;
                            o.rule_keys.clear();
                            o.release_attempts = 0;
                            o.next_retry_ms = None;
                            o.last_error = None;
                            o.notified_release_stuck = false;
                        }
                        d.pauses.shift_remove(&ck);
                    }
                });
            }
            ref other if is_unreachable_outcome(other) => {
                // Item 2: unreachable dish does NOT count as a failed try!
                let _ = update_rules(folder, |f| {
                    if let Some(o) = f
                        .dishes
                        .get_mut(dish_id)
                        .and_then(|d| d.ownership.get_mut(&ck))
                    {
                        o.last_attempt_ms = Some(now_ms);
                        o.next_retry_ms = Some(now_ms + RELEASE_FAST_RETRY_MS);
                    }
                });
            }
            other => {
                let err_msg = match other {
                    DeviceWriteOutcome::Failed { message, .. }
                    | DeviceWriteOutcome::NoEffect { message }
                    | DeviceWriteOutcome::NeedsConfirmMissing { message, .. } => message,
                    DeviceWriteOutcome::SignedOut => "Your Starlink login expired.".into(),
                    _ => "Couldn't unpause device.".into(),
                };
                let mut should_notify = false;
                let _ = update_rules(folder, |f| {
                    if let Some(o) = f
                        .dishes
                        .get_mut(dish_id)
                        .and_then(|d| d.ownership.get_mut(&ck))
                    {
                        o.release_attempts = o.release_attempts.saturating_add(1);
                        o.still_paused = true;
                        o.last_attempt_ms = Some(now_ms);
                        o.next_retry_ms = Some(next_release_retry_ms(now_ms, o.release_attempts));
                        o.last_error = Some(err_msg.clone());
                        if !o.notified_release_stuck {
                            o.notified_release_stuck = true;
                            should_notify = true;
                        }
                    }
                });
                if should_notify {
                    notify::rule_notice(
                        &format!("{label} is still paused"),
                        "Couldn't release it automatically. Uplook will keep trying — or tap Unpause in Network.",
                    );
                }
            }
        }
    }
}

/// Immediately attempt to release a list of rule-paused devices (used before Sign out,
/// turning off background recording, or deleting a rule — item 3).
pub fn release_devices_now(
    account: &mut Account,
    folder: &Path,
    devices: &[RulePausedDevice],
) -> ReleaseBatchResult {
    let mut result = ReleaseBatchResult::default();
    let mut saved_configs = SavedRouterConfigs::load(Some(folder.to_path_buf()));
    for dev in devices {
        let Some(router_id) = dev.router_id.as_deref() else {
            result.still_paused.push((
                dev.label.clone(),
                "No main router known for this dish.".into(),
            ));
            continue;
        };
        let Some(client_id) = dev.client_id else {
            result
                .still_paused
                .push((dev.label.clone(), "Device has no router ID.".into()));
            continue;
        };
        let live_clients = load_rules(folder)
            .dishes
            .get(&dev.dish_id)
            .map(|d| d.last_clients.clone())
            .unwrap_or_default();
        let live_stub = live_clients
            .iter()
            .find(|c| c["clientId"].as_u64() == Some(client_id))
            .cloned()
            .unwrap_or_else(|| {
                serde_json::json!({
                    "clientId": client_id,
                    "macAddress": dev.mac_address.as_deref().unwrap_or(""),
                    "givenName": dev.label,
                })
            });

        struct BatchReleaseHooks;
        impl WriteHooks for BatchReleaseHooks {
            fn still_valid(&self) -> Result<(), String> {
                Ok(())
            }
            fn check_host(&self, _: Option<&Value>) -> Result<(), String> {
                Ok(())
            }
        }

        let req = DeviceWriteRequest {
            dish_id: &dev.dish_id,
            router_id,
            client_id,
            paused: Some(false),
            new_name: None,
            live: &live_stub,
            live_clients: &live_clients,
            allow_missing: false,
            lock_folder: Some(folder),
            lock_timeout: LOCK_TIMEOUT,
        };
        let mut hooks = BatchReleaseHooks;
        match execute_device_write(account, &mut saved_configs, &req, &mut hooks) {
            DeviceWriteOutcome::Confirmed { .. }
            | DeviceWriteOutcome::ConfirmedWithWarning { .. } => {
                result.released.push(dev.label.clone());
                let _ = update_rules(folder, |f| {
                    if let Some(d) = f.dishes.get_mut(&dev.dish_id) {
                        if let Some(o) = d.ownership.get_mut(&dev.client_key) {
                            o.rule_paused = false;
                            o.still_paused = false;
                            o.in_doubt = false;
                            o.rule_keys.clear();
                            o.release_attempts = 0;
                            o.next_retry_ms = None;
                            o.last_error = None;
                            o.notified_release_stuck = false;
                        }
                        d.pauses.shift_remove(&dev.client_key);
                    }
                });
            }
            other => {
                let why = match other {
                    DeviceWriteOutcome::Failed { message, .. }
                    | DeviceWriteOutcome::NoEffect { message }
                    | DeviceWriteOutcome::NeedsConfirmMissing { message, .. } => message,
                    DeviceWriteOutcome::SignedOut => "Your Starlink login expired.".into(),
                    _ => "Couldn't release device.".into(),
                };
                result.still_paused.push((dev.label.clone(), why));
            }
        }
    }
    result
}

/// Evaluate all dishes' schedules/countdowns/retries in the background recorder's 15s tick.
/// Only talks to the router when a rule actually needs to pause, release, or retry (items 7 & 8).
pub fn tick_all_dishes(
    account: &mut Account,
    store: &Store,
    folder: &Path,
    now_ms: f64,
    sleep_jumped: bool,
) {
    if !sleep_jumped && !any_rule_due(folder, now_ms) {
        return;
    }
    let file = load_rules(folder);
    let targets: Vec<(String, String)> = file
        .dishes
        .iter()
        .filter_map(|(dish_id, dish)| Some((dish_id.clone(), dish.router_id.clone()?)))
        .collect();
    if targets.is_empty() {
        return;
    }
    let auto_host = HostNetworkIdentity::default();
    for (dish_id, router_id) in targets {
        evaluate_and_apply_dish(
            account,
            Some(store),
            folder,
            &dish_id,
            &router_id,
            None,
            now_ms,
            &auto_host,
            sleep_jumped,
        );
    }
}

/// Helper to read fresh router clients only if needed (never adds an idle poll).
pub fn read_clients_for_rules(
    account: &mut Account,
    router_id: &str,
) -> Result<Vec<Value>, CloudError> {
    let mut reply = account.read(router_id, Read::RouterClients)?;
    Ok(match reply["clients"].take() {
        Value::Array(items) => items,
        _ => Vec::new(),
    })
}
