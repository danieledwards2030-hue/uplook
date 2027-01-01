//! Persistent network rules (data limits, countdowns, schedules, groups), pause
//! ownership records, retry policy, and shared evaluation/execution used by both
//! the desktop app and the background recorder.

use crate::host::{
    DevicePrefs, PREFS_UNREADABLE, client_matches_host, detect_host_identity, joined_component,
};
use crate::store::Store;
use crate::{notify, usage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::Path;
use uplook_cloud::{
    Account, CloudError, DeviceWriteOutcome, DeviceWriteRequest, LOCK_TIMEOUT, Read,
    SavedRouterConfigs, Settled, WriteHooks, execute_device_write, find_missing_configs,
    is_permanently_blocked, router_config_is_complete, write_private_json,
};
use uplook_core::client_rates::usage_key;
use uplook_core::data_meter::{
    MeterCycle, MeterEvent, MeterReading, MeterRule, MeterRuleTerms, evaluate_meters,
    format_allowance, format_duration,
};
use uplook_core::device_group::{DeviceGroup, GroupAllowance, new_group_id, project_group_rules};
use uplook_core::device_pause::{
    DevicePause, DevicePauses, PauseAction, PauseState, blocks_landed, clear_settled_overrides,
    forget_settled, note_pause, released_by_hand,
};
use uplook_core::host_identity::HostNetworkIdentity;
use uplook_core::local_time::wall;
use uplook_core::schedule::{Schedule, ScheduleMode};

pub const RULES_FILE: &str = "rules.json";
const RULES_LOCK_FILE: &str = "rules.lock";
pub const RULES_UNREADABLE: &str = "Your saved rules could not be read, so no rule is running.";

/// Stop trying to pause after this many failed attempts (does NOT apply to releasing).
pub const MAX_PAUSE_ATTEMPTS: u32 = 3;
/// Exact user-facing text when pausing stops after 3 failed attempts.
pub const PAUSE_STOPPED_MESSAGE: &str = "Stopped trying to pause after 3 attempts";
/// A dish that hasn't reported in this window is treated as off/quiet (item 9).
pub const DISH_REPORTED_WITHIN_MS: f64 = 3_600_000.0;

/// Exact user-facing text for countdown rules (item 9).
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
/// How long an unexplained empty settings list is left alone.
const EMPTY_RECHECK_MS: f64 = 24.0 * 3_600_000.0;
/// Retry delay for failed pause attempts and in-doubt reconciles (5 minutes).
pub const PAUSE_RETRY_MS: f64 = 5.0 * 60_000.0;
const RULE_ABORTED: &str = "__rule_aborted__";

const SHORT_DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const SHORT_MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Format a local timestamp as `Fri 22:00`, or `Jan 1 00:00` if more than 6 days away.
pub fn format_local_day_time(ms: i64, now_ms: f64) -> String {
    let dt = wall(ms);
    let diff_days = ((ms as f64) - now_ms).abs() / 86_400_000.0;
    if diff_days >= 6.0 {
        let mon = SHORT_MONTHS
            .get((dt.month() as usize).saturating_sub(1))
            .copied()
            .unwrap_or("");
        format!("{mon} {} {:02}:{:02}", dt.day(), dt.hour(), dt.minute())
    } else {
        let day = SHORT_DAYS
            .get(dt.weekday().to_sunday_zero_offset() as usize)
            .copied()
            .unwrap_or("");
        format!("{day} {:02}:{:02}", dt.hour(), dt.minute())
    }
}

/// Human-readable schedule summary with days, times, and next change (items 6, 7, 15).
pub fn format_schedule_summary(schedule: &Schedule, now_ms: f64) -> String {
    let verb = match schedule.mode {
        ScheduleMode::Block => "Pause",
        ScheduleMode::Allow => "Allow only",
    };
    let windows: Vec<String> = schedule
        .windows
        .iter()
        .map(|w| {
            let mut days = w.weekdays.clone();
            days.sort_unstable();
            days.dedup();
            let day_str = if days.len() == 7 {
                "Every day".to_owned()
            } else if days == [1, 2, 3, 4, 5] {
                "Mon–Fri".to_owned()
            } else if days == [0, 6] {
                "Sat–Sun".to_owned()
            } else {
                days.iter()
                    .filter_map(|d| SHORT_DAYS.get(*d as usize).copied())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let sh = (w.start_minute / 60).clamp(0, 24);
            let sm = (w.start_minute % 60).clamp(0, 59);
            let eh = (w.end_minute / 60).clamp(0, 24);
            let em = (w.end_minute % 60).clamp(0, 59);
            format!("{day_str} {sh:02}:{sm:02}–{eh:02}:{em:02}")
        })
        .collect();
    let seg = schedule.segment(now_ms as i64);
    if schedule.blocked_at(seg.end_ms) == seg.blocked {
        return format!("{verb}: {} · No change scheduled", windows.join("; "));
    }
    let next_verb = if seg.blocked {
        "allowed again"
    } else {
        "pauses"
    };
    let next_day = format_local_day_time(seg.end_ms, now_ms);
    format!(
        "{verb}: {} · Next: {next_verb} {next_day}",
        windows.join("; ")
    )
}

/// Explain when an overridden rule will next apply (item 2).
pub fn format_next_apply(rule: &MeterRule, now_ms: f64) -> String {
    if let Some(sched) = rule.schedule.as_ref().filter(|s| s.active())
        && rule.window_shut()
    {
        let seg = sched.segment(now_ms as i64);
        if sched.blocked_at(seg.end_ms) == seg.blocked {
            return "no change scheduled".to_owned();
        }
        let after = sched.segment(seg.end_ms);
        if !after.blocked && sched.blocked_at(after.end_ms) {
            return format!(
                "rule next applies {}",
                format_local_day_time(after.end_ms, now_ms)
            );
        }
        return "won't pause again until the next scheduled window".to_owned();
    }
    if rule.allocation_bytes > 0.0 && rule.period_end_ms.is_finite() {
        return format!(
            "rule next applies {}",
            format_local_day_time(rule.period_end_ms as i64, now_ms)
        );
    }
    if rule.countdown_ms.is_some() {
        return "won't pause again until you restart it".to_owned();
    }
    "won't pause again until the next period".to_owned()
}

/// Compute the next release retry timestamp (5m for first 3 tries, then hourly).
pub fn next_release_retry_ms(now_ms: f64, attempts: u32) -> f64 {
    if attempts <= 3 {
        now_ms + RELEASE_FAST_RETRY_MS
    } else {
        now_ms + RELEASE_SLOW_RETRY_MS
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
    /// True if paused manually in Uplook, the Starlink app, or handed over via "Keep paused".
    /// Never auto-released.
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
    /// True when a rule tried to release this device and failed/couldn't confirm — stays "Still paused" until released.
    #[serde(default)]
    pub still_paused: bool,
    /// True when Uplook confirmed this device is currently paused by rules.
    #[serde(default)]
    pub rule_paused: bool,
    /// True only after a `wifiGetClients` read showed `blocked: true` since this pause started.
    /// Legacy `confirmed_ms` entries written before this field existed have `false` and are
    /// treated as not yet seen.
    #[serde(default)]
    pub list_confirmed: bool,
}

impl PauseOwnership {
    fn pause_took_effect(&mut self) {
        self.in_doubt = false;
        self.rule_paused = true;
        self.still_paused = false;
        self.list_confirmed = false;
        self.waiting_reconnect = false;
        self.pause_attempts = 0;
        self.release_attempts = 0;
        self.next_retry_ms = None;
        self.last_error = None;
        self.notified_pause_stopped = false;
        self.notified_release_stuck = false;
    }

    pub fn pause_stopped(&self) -> bool {
        self.pause_attempts >= MAX_PAUSE_ATTEMPTS
    }

    pub fn is_owned_by_rules(&self) -> bool {
        !self.by_hand && (self.rule_paused || self.in_doubt || self.still_paused)
    }
}

fn applied(client_key: &str, now_ms: f64, confirmed_ms: Option<f64>) -> DevicePause {
    DevicePause {
        client_key: client_key.to_owned(),
        state: PauseState::Applied,
        checked_ms: Some(now_ms),
        attempted: Some(PauseAction::Pause),
        error: None,
        confirmed_ms,
        overridden: None,
    }
}

/// Optional human-readable metadata per rule (device label, enabled state).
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
    /// Temporary snooze expiry (epoch ms). When `> now_ms`, the rule does not hold or pause its device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until_ms: Option<f64>,
}

impl RuleMeta {
    pub fn is_snoozed_at(&self, now_ms: f64) -> bool {
        self.snoozed_until_ms.is_some_and(|until| until > now_ms)
    }

    pub fn is_active_at(&self, now_ms: f64) -> bool {
        self.enabled && !self.is_snoozed_at(now_ms)
    }
}

fn rule_active_at(meta: &BTreeMap<String, RuleMeta>, rule_key: &str, now_ms: f64) -> bool {
    meta.get(rule_key).is_none_or(|m| m.is_active_at(now_ms))
}

/// Per-dish rules, groups, ownership state, and last known router context.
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
    /// When this dish last reported to Starlink (item 9: skip dishes quiet > 1 hour).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reported_ms: Option<f64>,
    /// Last known live clients (for "Will apply when it reconnects" / labels / offline unpause).
    #[serde(default)]
    pub last_clients: Vec<Value>,
    /// True when a rule write was paused waiting for the user to confirm whether any
    /// device on this router has been renamed, paused, or given a schedule.
    #[serde(default)]
    pub needs_empty_confirm: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_confirm_router_id: Option<String>,
    #[serde(default)]
    pub notified_empty_confirm: bool,
    /// When the user said that this router should have saved settings. Rules wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_declined_ms: Option<f64>,
    /// Running totals of the devices with rules, by device key.
    #[serde(default)]
    pub counters: BTreeMap<String, SteadyCounter>,
    /// Set after a WiFi subnet change until Uplook confirms it still recognizes this computer.
    #[serde(default)]
    pub host_recheck_after_subnet: bool,
}

/// The router's byte counters start again at zero when it restarts or a device rejoins.
/// Data limits count against these totals, which only ever go up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SteadyCounter {
    pub last_rx: f64,
    pub last_tx: f64,
    pub total_rx: f64,
    pub total_tx: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ms: Option<f64>,
}

/// A small step back can be the app and the recorder reading moments apart.
const STALE_READ_BYTES: f64 = 200e6;
/// The same when the router does not say whether the device has just joined.
const STALE_READ_SHARE: f64 = 0.1;

impl SteadyCounter {
    /// `joined_ms` is when the device's connection began, and `oldest_ms` when the oldest
    /// on this router did.
    fn advance(
        &mut self,
        (rx, tx): (f64, f64),
        joined_ms: Option<f64>,
        oldest_ms: Option<f64>,
        now_ms: f64,
    ) {
        let is_since = |at: f64| self.last_ms.map(|last| at > last);
        // A wired device has no time of its own. If all the others have only just joined,
        // the router has restarted. If not, it can still have been unplugged.
        let has_joined = joined_ms.and_then(is_since).or_else(|| {
            let all_new = oldest_ms.and_then(is_since)?;
            all_new.then_some(true)
        });
        let stale = |now: f64, last: f64| {
            let back = last - now;
            match has_joined {
                Some(true) => false,
                Some(false) => now > last / 2.0 && back < STALE_READ_BYTES,
                None => back <= last * STALE_READ_SHARE && back < STALE_READ_BYTES,
            }
        };
        if rx >= self.last_rx && tx >= self.last_tx {
            self.total_rx += rx - self.last_rx;
            self.total_tx += tx - self.last_tx;
        } else if stale(rx, self.last_rx) && stale(tx, self.last_tx) {
            return;
        } else {
            self.total_rx += rx;
            self.total_tx += tx;
        }
        self.last_rx = rx;
        self.last_tx = tx;
        self.last_ms = Some(now_ms);
    }
}

impl DishRules {
    /// The running total for a device, started from its rules or from what the router says.
    /// Rules move onto it with their usage so far.
    fn steady_counter(&mut self, client_key: &str, rx: f64, tx: f64) -> &mut SteadyCounter {
        let rules = &mut self.rules;
        self.counters
            .entry(client_key.to_owned())
            .or_insert_with(|| {
                let theirs = || rules.iter().filter(|r| r.client_key == client_key);
                let seen_rx = theirs().map(|r| r.observed_rx).fold(0.0, f64::max);
                let seen_tx = theirs().map(|r| r.observed_tx).fold(0.0, f64::max);
                // Nothing seen yet: what the counters already hold is not this rule's.
                let (start_rx, start_tx) = if seen_rx + seen_tx > 0.0 {
                    (seen_rx, seen_tx)
                } else {
                    (rx, tx)
                };
                for rule in rules.iter_mut().filter(|r| r.client_key == client_key) {
                    let used_rx = (rule.observed_rx - rule.anchor_rx).max(0.0);
                    let used_tx = (rule.observed_tx - rule.anchor_tx).max(0.0);
                    rule.observed_rx = start_rx;
                    rule.observed_tx = start_tx;
                    rule.anchor_rx = start_rx - used_rx;
                    rule.anchor_tx = start_tx - used_tx;
                }
                SteadyCounter {
                    last_rx: start_rx,
                    last_tx: start_tx,
                    total_rx: start_rx,
                    total_tx: start_tx,
                    last_ms: None,
                }
            })
    }

    /// The router's empty settings list has not been explained, so asking it again would
    /// only read the same thing. Lets one try through a day after a "yes, keep waiting".
    fn awaits_empty_answer(&self, saved: &SavedRouterConfigs, router: &str, now_ms: f64) -> bool {
        let asked =
            self.needs_empty_confirm && self.empty_confirm_router_id.as_deref() == Some(router);
        let declined = self
            .empty_declined_ms
            .is_some_and(|at| (0.0..EMPTY_RECHECK_MS).contains(&(now_ms - at)));
        (asked || declined) && !saved.is_empty_confirmed(router) && saved.get(router).is_empty()
    }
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

fn lock_state(folder: &Path) -> Result<StateLock, String> {
    let _ = fs::create_dir_all(folder);
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let lock = || {
        let file = options.open(folder.join(RULES_LOCK_FILE))?;
        file.lock().map(|()| StateLock(file))
    };
    lock().map_err(|e: std::io::Error| format!("Your rules could not be locked: {e}"))
}

/// What `rules.json` holds. Only a missing file means there are no rules: treating an
/// unreadable one the same way would erase them on the next change.
pub fn read_rules(folder: &Path) -> Result<RulesFile, String> {
    let text = match fs::read_to_string(folder.join(RULES_FILE)) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(RulesFile::default()),
        Err(e) => return Err(format!("{RULES_UNREADABLE} ({e})")),
    };
    let mut parsed: RulesFile =
        serde_json::from_str(&text).map_err(|_| RULES_UNREADABLE.to_owned())?;
    for dish in parsed.dishes.values_mut() {
        dish.rules = dish.rules.drain(..).map(MeterRule::restored).collect();
    }
    Ok(parsed)
}

type RulesCacheEntry = (Option<std::time::SystemTime>, Option<u64>, RulesFile);
static RULES_CACHE: std::sync::LazyLock<
    std::sync::Mutex<HashMap<std::path::PathBuf, RulesCacheEntry>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

fn rules_stat(folder: &Path) -> (Option<std::time::SystemTime>, Option<u64>) {
    match fs::metadata(folder.join(RULES_FILE)) {
        Ok(m) => (m.modified().ok(), Some(m.len())),
        Err(_) => (None, None),
    }
}

fn invalidate_rules_cache(folder: &Path) {
    if let Ok(mut cache) = RULES_CACHE.lock() {
        cache.remove(folder);
    }
}

/// Load `rules.json` without modifying it. Cached by `(path, mtime, len)` so UI frames
/// do not re-read and parse JSON repeatedly. Empty if it is unreadable.
pub fn load_rules(folder: &Path) -> RulesFile {
    let (mtime, len) = rules_stat(folder);
    if let Ok(cache) = RULES_CACHE.lock()
        && let Some((c_mtime, c_len, c_file)) = cache.get(folder)
        && *c_mtime == mtime
        && *c_len == len
    {
        return c_file.clone();
    }
    let loaded = read_rules(folder).unwrap_or_default();
    if let Ok(mut cache) = RULES_CACHE.lock() {
        cache.insert(folder.to_path_buf(), (mtime, len, loaded.clone()));
    }
    loaded
}

/// Put an unreadable `rules.json` aside, on the user's word, and begin with no rules.
pub fn set_unreadable_rules_aside(folder: &Path) -> Result<(), String> {
    let _lock = lock_state(folder)?;
    if read_rules(folder).is_ok() {
        return Ok(());
    }
    let aside = format!("{RULES_FILE}.unreadable-{:.0}", crate::now_ms());
    let res = fs::rename(folder.join(RULES_FILE), folder.join(aside)).map_err(|e| e.to_string());
    invalidate_rules_cache(folder);
    res
}

/// Atomically save `rules.json` with `0600` permissions.
pub fn save_rules(folder: &Path, rules: &RulesFile) -> Result<(), String> {
    let res = write_private_json(folder, RULES_FILE, rules).map_err(|e| e.to_string());
    invalidate_rules_cache(folder);
    res
}

/// Read-modify-write `rules.json` under the short state lock so app and recorder never clobber each other (item 8).
pub fn update_rules<R>(folder: &Path, f: impl FnOnce(&mut RulesFile) -> R) -> Result<R, String> {
    let _lock = lock_state(folder)?;
    let mut file = read_rules(folder)?;
    let before = file.clone();
    let out = f(&mut file);
    if file != before {
        save_rules(folder, &file)?;
    }
    Ok(out)
}

/// The device marked as this computer, and the manual joins.
type HostContext = (Option<String>, Vec<(String, String)>);

/// Resolve the effective This Mac pick and manual joins for a dish, always reading
/// `device-prefs.json` directly so existing picks and joins work with zero extra action (item 2).
pub fn effective_host_context(
    folder: &Path,
    dish_id: &str,
    dish: &DishRules,
) -> Result<HostContext, String> {
    let prefs = DevicePrefs::load_from(folder);
    if prefs.is_unreadable() {
        return Err(PREFS_UNREADABLE.to_owned());
    }
    let prefs = prefs.dish(dish_id);
    let chosen_host = prefs
        .host_client_key
        .or_else(|| dish.chosen_host_key.clone());
    let mut joined = prefs.joined;
    for pair in &dish.joined {
        if !joined.contains(pair) {
            joined.push(pair.clone());
        }
    }
    Ok((chosen_host, joined))
}

/// Sync the user's "This Mac" pick, manual joins, and main router id into `rules.json`.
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

/// Keep the chosen host and manual joins in `rules.json` aligned with `device-prefs.json`.
pub fn sync_host_prefs(
    folder: &Path,
    dish_id: &str,
    chosen_host_key: Option<&str>,
    joined: &[(String, String)],
) {
    let _ = update_rules(folder, |file| {
        if let Some(dish) = file.dishes.get_mut(dish_id) {
            dish.chosen_host_key = chosen_host_key.map(str::to_owned);
            dish.joined = joined.to_vec();
        }
    });
}

/// Clear cached host picks and manual joins from `rules.json` when starting over from damaged prefs.
pub fn clear_all_host_prefs(folder: &Path) {
    let _ = update_rules(folder, |file| {
        for dish in file.dishes.values_mut() {
            dish.chosen_host_key = None;
            dish.joined.clear();
        }
    });
}

/// Mark that a WiFi subnet change was sent so rules refuse pausing until this computer is recognized again.
pub fn mark_subnet_changed(folder: &Path, dish_id: &str) {
    let _ = update_rules(folder, |file| {
        let dish = file.dishes.entry(dish_id.to_owned()).or_default();
        dish.host_recheck_after_subnet = true;
        dish.last_clients.clear();
    });
}

/// Clear the post-subnet-change host recheck flag once this computer is recognized again.
pub fn clear_subnet_recheck(folder: &Path, dish_id: &str) {
    let _ = update_rules(folder, |file| {
        if let Some(dish) = file.dishes.get_mut(dish_id) {
            dish.host_recheck_after_subnet = false;
        }
    });
}

/// Update when a dish last reported to Starlink (used by item 9 to skip quiet dishes).
pub fn note_dish_reported(folder: &Path, dish_id: &str, reported_ms: f64) {
    let _ = update_rules(folder, |file| {
        if let Some(dish) = file.dishes.get_mut(dish_id) {
            dish.last_reported_ms = Some(reported_ms);
        }
    });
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
            entry.by_hand = true;
            entry.in_doubt = false;
            entry.rule_paused = false;
            entry.still_paused = false;
            entry.list_confirmed = false;
            entry.pause_attempts = 0;
            entry.release_attempts = 0;
            entry.last_error = None;
            entry.notified_release_stuck = false;
        } else {
            entry.by_hand = false;
            entry.in_doubt = false;
            entry.rule_paused = false;
            entry.still_paused = false;
            entry.list_confirmed = false;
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

/// Which enabled (and non-snoozed) rules currently hold `client_key` paused.
pub fn holding_rule_keys(
    rules: &[MeterRule],
    meta: &BTreeMap<String, RuleMeta>,
    client_key: &str,
) -> Vec<String> {
    holding_rule_keys_at(rules, meta, client_key, crate::now_ms())
}

pub fn holding_rule_keys_at(
    rules: &[MeterRule],
    meta: &BTreeMap<String, RuleMeta>,
    client_key: &str,
    now_ms: f64,
) -> Vec<String> {
    rules
        .iter()
        .filter(|r| r.client_key == client_key)
        .filter(|r| r.auto_pause)
        .filter(|r| rule_active_at(meta, &r.key(), now_ms))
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
                let other_holding = dish.rules.iter().any(|r| {
                    r.client_key == *client_key
                        && r.key() != deleting_rk
                        && r.auto_pause
                        && rule_active_at(&dish.meta, &r.key(), crate::now_ms())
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

/// Each device's raw counters, once. The router sometimes leaves them out, which is no
/// reading, not zero.
fn client_counters(clients: &[Value]) -> BTreeMap<String, (f64, f64)> {
    clients
        .iter()
        .filter(|c| usage::is_device(c))
        .filter_map(|c| {
            let rx = uplook_cloud::number(&c["rxStats"]["bytes"])?;
            let tx = uplook_cloud::number(&c["txStats"]["bytes"])?;
            let key = usage_key(c["clientId"].as_u64(), c["macAddress"].as_str());
            Some((key, (rx, tx)))
        })
        .collect()
}

/// When each device's connection began, where the router says, and the oldest of them.
fn joined_times(clients: &[Value], now_ms: f64) -> (HashMap<String, f64>, Option<f64>) {
    let joined: HashMap<String, f64> = clients
        .iter()
        .filter_map(|c| {
            let connected_s = uplook_cloud::number(&c["associatedTimeS"]).filter(|s| *s > 0.0)?;
            let key = usage_key(c["clientId"].as_u64(), c["macAddress"].as_str());
            Some((key, now_ms - connected_s * 1000.0))
        })
        .collect();
    let oldest = joined.values().copied().reduce(f64::min);
    (joined, oldest)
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
    counters: Option<(f64, f64)>,
    now_ms: f64,
) -> Result<MeterRule, String> {
    update_rules(folder, |file| {
        let dish = file.dishes.entry(dish_id.to_owned()).or_default();
        if let Some(rid) = router_id {
            dish.router_id = Some(rid.to_owned());
        }
        if let Some((rx, tx)) = counters {
            dish.steady_counter(client_key, rx, tx);
        }
        let (lifetime_rx, lifetime_tx) = dish
            .counters
            .get(client_key)
            .map_or((0.0, 0.0), |c| (c.total_rx, c.total_tx));
        let rk = uplook_core::data_meter::rule_key(client_key, None);
        let existing = dish.rules.iter().find(|r| r.key() == rk);
        let cycle_changed = existing.is_some_and(|prev| prev.cycle != cycle);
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
        if written.allocation_bytes <= 0.0 {
            written.acted_this_cycle = false;
        } else if cycle_changed {
            written.anchor_rx = lifetime_rx;
            written.anchor_tx = lifetime_tx;
            written.observed_rx = lifetime_rx;
            written.observed_tx = lifetime_tx;
            written.acted_this_cycle = false;
        }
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
                snoozed_until_ms: None,
            },
        );
        if let Some(own) = dish.ownership.get_mut(client_key) {
            own.pause_attempts = 0;
            own.notified_pause_stopped = false;
            own.last_error = None;
            own.next_retry_ms = None;
        }
        if let Some(pause) = dish.pauses.get_mut(client_key) {
            pause.overridden = None;
        }
        written
    })
}

/// Add or update a device group rule (shared or per-device allowance — item 11).
#[allow(clippy::too_many_arguments)]
pub fn upsert_group_rule(
    folder: &Path,
    dish_id: &str,
    router_id: Option<&str>,
    existing_group_id: Option<&str>,
    name: &str,
    member_keys: Vec<String>,
    member_meta: &[(String, Option<u64>, String, Option<String>)],
    allocation_bytes: f64,
    auto_pause: bool,
    cycle: MeterCycle,
    mode: GroupAllowance,
    countdown_ms: Option<f64>,
    schedule: Option<Schedule>,
    live_clients: &[Value],
    now_ms: f64,
) -> Result<String, String> {
    update_rules(folder, |file| {
        let dish = file.dishes.entry(dish_id.to_owned()).or_default();
        if let Some(rid) = router_id {
            dish.router_id = Some(rid.to_owned());
        }
        let group_id = existing_group_id
            .map(str::to_owned)
            .unwrap_or_else(|| new_group_id(&dish.groups, now_ms as u64));
        let created_ms = dish
            .groups
            .iter()
            .find(|g| g.group_id == group_id)
            .map_or(now_ms, |g| g.created_ms);
        let existing_enabled = dish
            .rules
            .iter()
            .filter(|r| r.group_id.as_deref() == Some(&group_id))
            .find_map(|r| dish.meta.get(&r.key()).map(|m| m.enabled))
            .unwrap_or(true);
        let old_group_rule_keys: HashSet<String> = dish
            .rules
            .iter()
            .filter(|r| r.group_id.as_deref() == Some(&group_id))
            .map(MeterRule::key)
            .collect();
        let old_cycles: HashMap<String, MeterCycle> = dish
            .rules
            .iter()
            .filter(|r| r.group_id.as_deref() == Some(&group_id))
            .map(|r| (r.key(), r.cycle))
            .collect();
        let group = DeviceGroup {
            group_id: group_id.clone(),
            name: name.to_owned(),
            member_keys: member_keys.clone(),
            allocation_bytes,
            auto_pause,
            cycle,
            mode,
            countdown_ms,
            schedule,
            updated_ms: now_ms,
            created_ms,
        };
        if let Some(slot) = dish.groups.iter_mut().find(|g| g.group_id == group_id) {
            *slot = group;
        } else {
            dish.groups.push(group);
        }
        for (key, (rx, tx)) in client_counters(live_clients) {
            if member_keys.contains(&key) {
                dish.steady_counter(&key, rx, tx);
            }
        }
        let counters: Vec<MeterReading> = dish
            .counters
            .iter()
            .map(|(key, counter)| MeterReading {
                client_key: key.clone(),
                lifetime_rx: counter.total_rx,
                lifetime_tx: counter.total_tx,
            })
            .collect();
        dish.rules = project_group_rules(&dish.groups, &dish.rules, &counters, now_ms);
        let new_shared = uplook_core::data_meter::shared_usage_by_group(&dish.rules);
        for r in &mut dish.rules {
            if r.group_id.as_deref() != Some(&group_id) {
                continue;
            }
            if r.allocation_bytes <= 0.0 {
                r.acted_this_cycle = false;
            } else if old_cycles
                .get(&r.key())
                .is_some_and(|prev| *prev != r.cycle)
            {
                let (rx, tx) = dish
                    .counters
                    .get(&r.client_key)
                    .map_or((0.0, 0.0), |c| (c.total_rx, c.total_tx));
                r.anchor_rx = rx;
                r.anchor_tx = tx;
                r.observed_rx = rx;
                r.observed_tx = tx;
                r.acted_this_cycle = false;
            } else {
                r.acted_this_cycle &= r.charged_bytes(&new_shared) >= r.allocation_bytes;
            }
        }
        let new_group_rule_keys: HashSet<String> = member_keys
            .iter()
            .map(|ck| uplook_core::data_meter::rule_key(ck, Some(&group_id)))
            .collect();
        for stale_rk in old_group_rule_keys.difference(&new_group_rule_keys) {
            dish.meta.remove(stale_rk);
            for own in dish.ownership.values_mut() {
                own.rule_keys.retain(|k| k != stale_rk);
            }
        }
        for (ck, cid, lbl, mac) in member_meta {
            let rk = uplook_core::data_meter::rule_key(ck, Some(&group_id));
            let prev = dish.meta.get(&rk);
            let enabled = prev.map_or(existing_enabled, |m| m.enabled);
            dish.meta.insert(
                rk,
                RuleMeta {
                    label: if lbl.is_empty() || lbl == ck {
                        prev.map_or_else(|| lbl.clone(), |m| m.label.clone())
                    } else {
                        lbl.clone()
                    },
                    client_id: cid.or_else(|| prev.and_then(|m| m.client_id)),
                    mac_address: mac
                        .clone()
                        .or_else(|| prev.and_then(|m| m.mac_address.clone())),
                    enabled,
                    snoozed_until_ms: None,
                },
            );
            if let Some(own) = dish.ownership.get_mut(ck) {
                own.pause_attempts = 0;
                own.notified_pause_stopped = false;
                own.last_error = None;
                own.next_retry_ms = None;
            }
            if let Some(pause) = dish.pauses.get_mut(ck) {
                pause.overridden = None;
            }
        }
        group_id
    })
}

/// Enable or disable an entire group rule without deleting it (item 4).
pub fn set_group_enabled(
    folder: &Path,
    dish_id: &str,
    group_id: &str,
    enabled: bool,
) -> Result<(), String> {
    update_rules(folder, |file| {
        let Some(dish) = file.dishes.get_mut(dish_id) else {
            return;
        };
        let keys: Vec<(String, String)> = dish
            .rules
            .iter()
            .filter(|r| r.group_id.as_deref() == Some(group_id))
            .map(|r| (r.key(), r.client_key.clone()))
            .collect();
        for (rk, ck) in keys {
            let meta = dish.meta.entry(rk.clone()).or_default();
            meta.enabled = enabled;
            if !enabled && let Some(own) = dish.ownership.get_mut(&ck) {
                own.rule_keys.retain(|k| k != &rk);
                own.next_retry_ms = None;
            }
        }
    })
}

/// Restart a group's countdown / data period now for the whole group (item 4).
pub fn restart_group(
    folder: &Path,
    dish_id: &str,
    group_id: &str,
    now_ms: f64,
) -> Result<(), String> {
    update_rules(folder, |file| {
        let Some(dish) = file.dishes.get_mut(dish_id) else {
            return;
        };
        let mut target_cks = Vec::new();
        for rule in dish
            .rules
            .iter_mut()
            .filter(|r| r.group_id.as_deref() == Some(group_id))
        {
            rule.restart(now_ms);
            rule.updated_ms = Some(now_ms);
            target_cks.push(rule.client_key.clone());
        }
        for ck in target_cks {
            if let Some(own) = dish.ownership.get_mut(&ck) {
                own.pause_attempts = 0;
                own.notified_pause_stopped = false;
                own.last_error = None;
                own.next_retry_ms = None;
            }
            if holding_rule_keys(&dish.rules, &dish.meta, &ck).is_empty() {
                dish.pauses.shift_remove(&ck);
            }
        }
    })
}

/// Delete a group and its projected member rules.
/// When `keep_paused` is true, any devices exclusively held by this group are handed over as `by_hand = true` (item 7).
pub fn delete_group(
    folder: &Path,
    dish_id: &str,
    group_id: &str,
    keep_paused: bool,
) -> Result<(), String> {
    update_rules(folder, |file| {
        let Some(dish) = file.dishes.get_mut(dish_id) else {
            return;
        };
        let group_rule_keys: Vec<String> = dish
            .rules
            .iter()
            .filter(|r| r.group_id.as_deref() == Some(group_id))
            .map(MeterRule::key)
            .collect();
        let member_keys: Vec<String> = dish
            .rules
            .iter()
            .filter(|r| r.group_id.as_deref() == Some(group_id))
            .map(|r| r.client_key.clone())
            .collect();
        dish.groups.retain(|g| g.group_id != group_id);
        dish.rules
            .retain(|r| r.group_id.as_deref() != Some(group_id));
        for rk in &group_rule_keys {
            dish.meta.remove(rk);
        }
        for ck in member_keys {
            let still_held = !holding_rule_keys(&dish.rules, &dish.meta, &ck).is_empty();
            if let Some(own) = dish.ownership.get_mut(&ck) {
                own.rule_keys.retain(|k| !group_rule_keys.contains(k));
                if keep_paused && !still_held && own.is_owned_by_rules() {
                    own.by_hand = true;
                    own.rule_paused = false;
                    own.still_paused = false;
                    own.in_doubt = false;
                    own.list_confirmed = false;
                    own.rule_keys.clear();
                    own.next_retry_ms = None;
                }
            }
        }
        forget_settled(&mut dish.pauses, &dish.rules);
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
        if let Some(ck) = target_ck {
            if let Some(own) = dish.ownership.get_mut(&ck) {
                own.pause_attempts = 0;
                own.notified_pause_stopped = false;
                own.last_error = None;
                own.next_retry_ms = None;
            }
            if holding_rule_keys(&dish.rules, &dish.meta, &ck).is_empty() {
                dish.pauses.shift_remove(&ck);
            }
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

/// Compute the next local 07:00 timestamp that is at least 60 minutes from `now_ms`.
pub fn next_morning_7am_ms(now_ms: f64) -> f64 {
    use chrono::{DateTime, Days, Local, NaiveTime};
    let now_dt = DateTime::from_timestamp_millis(now_ms.round() as i64)
        .map(|d| d.with_timezone(&Local))
        .unwrap_or_else(Local::now);
    let seven = NaiveTime::from_hms_opt(7, 0, 0).expect("valid time");
    let min_ms = now_ms + 3_600_000.0;
    for add_days in 0..=2u64 {
        if let Some(day) = now_dt.date_naive().checked_add_days(Days::new(add_days)) {
            let naive = day.and_time(seven);
            if let Some(local) = naive
                .and_local_timezone(Local)
                .earliest()
                .or_else(|| naive.and_local_timezone(Local).latest())
            {
                let ms = local.timestamp_millis() as f64;
                if ms >= min_ms {
                    return ms;
                }
            }
        }
    }
    now_ms + 8.0 * 3_600_000.0
}

/// Best-effort append to the per-device `rule_log` table without failing rule actions
/// or blocking the UI thread.
fn log_rule_event(
    store: Option<&Store>,
    folder: &Path,
    dish_id: &str,
    client_key: &str,
    at_ms: f64,
    action: &str,
    detail: &str,
) {
    if let Some(s) = store {
        let _ = s.add_rule_log(dish_id, client_key, at_ms, action, detail);
    } else {
        let folder = folder.to_path_buf();
        let dish_id = dish_id.to_owned();
        let client_key = client_key.to_owned();
        let action = action.to_owned();
        let detail = detail.to_owned();
        std::thread::spawn(move || {
            if let Ok(s) = Store::open(&folder) {
                let _ = s.add_rule_log(&dish_id, &client_key, at_ms, &action, &detail);
            }
        });
    }
}

fn format_short_local_time(ms: f64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%a %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| "later".into())
}

/// Temporarily snooze a rule until `until_ms`, returning any devices it exclusively owns that should be released.
pub fn snooze_rule(
    folder: &Path,
    dish_id: &str,
    rule_key: &str,
    until_ms: f64,
) -> Result<Vec<RulePausedDevice>, String> {
    let now = crate::now_ms();
    let mut logged_key: Option<String> = None;
    let res = update_rules(folder, |file| {
        let Some(dish) = file.dishes.get_mut(dish_id) else {
            return Vec::new();
        };
        let meta = dish
            .meta
            .entry(rule_key.to_owned())
            .or_insert_with(|| RuleMeta {
                enabled: true,
                ..Default::default()
            });
        meta.snoozed_until_ms = Some(until_ms);
        let mut to_release = Vec::new();
        if let Some(rule) = dish.rules.iter().find(|r| r.key() == rule_key) {
            let ck = rule.client_key.clone();
            logged_key = Some(ck.clone());
            let still_held = !holding_rule_keys_at(&dish.rules, &dish.meta, &ck, now).is_empty();
            if let Some(own) = dish.ownership.get_mut(&ck) {
                own.rule_keys.retain(|k| k != rule_key);
                own.next_retry_ms = None;
                if !still_held && own.is_owned_by_rules() {
                    to_release.push(RulePausedDevice {
                        dish_id: dish_id.to_owned(),
                        router_id: dish.router_id.clone(),
                        client_key: ck,
                        client_id: own.client_id,
                        label: own.label.clone(),
                        mac_address: own.mac_address.clone(),
                    });
                }
            }
        }
        to_release
    })?;
    if let Some(ck) = logged_key {
        let detail = format!("Snoozed until {}", format_short_local_time(until_ms));
        log_rule_event(None, folder, dish_id, &ck, now, "snoozed", &detail);
    }
    Ok(res)
}

/// End a rule's snooze immediately so it applies on the next tick.
pub fn unsnooze_rule(folder: &Path, dish_id: &str, rule_key: &str) -> Result<(), String> {
    let now = crate::now_ms();
    let mut logged_key: Option<String> = None;
    update_rules(folder, |file| {
        let Some(dish) = file.dishes.get_mut(dish_id) else {
            return;
        };
        if let Some(meta) = dish.meta.get_mut(rule_key) {
            meta.snoozed_until_ms = None;
        }
        if let Some(ck) = dish
            .rules
            .iter()
            .find(|r| r.key() == rule_key)
            .map(|r| r.client_key.clone())
        {
            logged_key = Some(ck.clone());
            if let Some(own) = dish.ownership.get_mut(&ck) {
                own.next_retry_ms = Some(now);
            }
        }
    })?;
    if let Some(ck) = logged_key {
        log_rule_event(
            None,
            folder,
            dish_id,
            &ck,
            now,
            "resumed",
            "Rule resumed by you",
        );
    }
    Ok(())
}

/// Temporarily snooze every rule in a group until `until_ms`, returning any devices it exclusively owns to release.
pub fn snooze_group(
    folder: &Path,
    dish_id: &str,
    group_id: &str,
    until_ms: f64,
) -> Result<Vec<RulePausedDevice>, String> {
    let now = crate::now_ms();
    let mut logged_keys: Vec<String> = Vec::new();
    let res = update_rules(folder, |file| {
        let Some(dish) = file.dishes.get_mut(dish_id) else {
            return Vec::new();
        };
        let pairs: Vec<(String, String)> = dish
            .rules
            .iter()
            .filter(|r| r.group_id.as_deref() == Some(group_id))
            .map(|r| (r.key(), r.client_key.clone()))
            .collect();
        for (rk, ck) in &pairs {
            dish.meta
                .entry(rk.clone())
                .or_insert_with(|| RuleMeta {
                    enabled: true,
                    ..Default::default()
                })
                .snoozed_until_ms = Some(until_ms);
            if !logged_keys.contains(ck) {
                logged_keys.push(ck.clone());
            }
        }
        let mut to_release = Vec::new();
        let mut seen = HashSet::new();
        for (rk, ck) in pairs {
            if let Some(own) = dish.ownership.get_mut(&ck) {
                own.rule_keys.retain(|k| k != &rk);
                own.next_retry_ms = None;
                let still_held =
                    !holding_rule_keys_at(&dish.rules, &dish.meta, &ck, now).is_empty();
                if !still_held && own.is_owned_by_rules() && seen.insert(ck.clone()) {
                    to_release.push(RulePausedDevice {
                        dish_id: dish_id.to_owned(),
                        router_id: dish.router_id.clone(),
                        client_key: ck,
                        client_id: own.client_id,
                        label: own.label.clone(),
                        mac_address: own.mac_address.clone(),
                    });
                }
            }
        }
        to_release
    })?;
    let detail = format!("Group snoozed until {}", format_short_local_time(until_ms));
    for ck in logged_keys {
        log_rule_event(None, folder, dish_id, &ck, now, "snoozed", &detail);
    }
    Ok(res)
}

/// End every rule's snooze in a group immediately.
pub fn unsnooze_group(folder: &Path, dish_id: &str, group_id: &str) -> Result<(), String> {
    let now = crate::now_ms();
    let mut logged_keys: Vec<String> = Vec::new();
    update_rules(folder, |file| {
        let Some(dish) = file.dishes.get_mut(dish_id) else {
            return;
        };
        let pairs: Vec<(String, String)> = dish
            .rules
            .iter()
            .filter(|r| r.group_id.as_deref() == Some(group_id))
            .map(|r| (r.key(), r.client_key.clone()))
            .collect();
        for (rk, ck) in pairs {
            if let Some(meta) = dish.meta.get_mut(&rk) {
                meta.snoozed_until_ms = None;
            }
            if !logged_keys.contains(&ck) {
                logged_keys.push(ck.clone());
            }
            if let Some(own) = dish.ownership.get_mut(&ck) {
                own.next_retry_ms = Some(now);
            }
        }
    })?;
    for ck in logged_keys {
        log_rule_event(
            None,
            folder,
            dish_id,
            &ck,
            now,
            "resumed",
            "Group rule resumed by you",
        );
    }
    Ok(())
}

/// Reset failed pause attempts so the user can retry pausing after "Stopped trying to pause after 3 attempts".
pub fn retry_rule_pause(folder: &Path, dish_id: &str, client_key: &str) -> Result<(), String> {
    let now_ms = crate::now_ms();
    update_rules(folder, |file| {
        let Some(dish) = file.dishes.get_mut(dish_id) else {
            return;
        };
        if let Some(own) = dish.ownership.get_mut(client_key) {
            own.pause_attempts = 0;
            own.notified_pause_stopped = false;
            own.last_error = None;
            own.next_retry_ms = Some(now_ms);
        }
    })
}

/// Record that the user confirmed no device on `router_id` has been renamed, paused,
/// or given a schedule, and let blocked rules try again immediately.
pub fn confirm_router_empty_ok(
    folder: &Path,
    dish_id: &str,
    router_id: &str,
) -> Result<(), String> {
    let mut saved = SavedRouterConfigs::load(Some(folder.to_path_buf()));
    saved.confirm_empty(router_id);
    update_rules(folder, |file| {
        let Some(dish) = file.dishes.get_mut(dish_id) else {
            return;
        };
        dish.needs_empty_confirm = false;
        dish.empty_confirm_router_id = None;
        dish.notified_empty_confirm = false;
        dish.empty_declined_ms = None;
        for own in dish.ownership.values_mut() {
            if own
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("Waiting for your answer"))
            {
                own.last_error = None;
                own.next_retry_ms = Some(crate::now_ms());
            }
        }
    })
}

/// Let waiting rules look at the router's settings again.
pub fn recheck_router_settings(folder: &Path, dish_id: &str) -> Result<(), String> {
    update_rules(folder, |file| {
        if let Some(dish) = file.dishes.get_mut(dish_id) {
            dish.empty_declined_ms = None;
            for own in dish.ownership.values_mut() {
                own.next_retry_ms = Some(crate::now_ms());
            }
        }
    })
}

/// Dismiss the empty-device-settings prompt without allowing rules to write.
pub fn decline_router_empty_ok(folder: &Path, dish_id: &str) -> Result<(), String> {
    update_rules(folder, |file| {
        let Some(dish) = file.dishes.get_mut(dish_id) else {
            return;
        };
        dish.needs_empty_confirm = false;
        dish.empty_confirm_router_id = None;
        dish.notified_empty_confirm = false;
        dish.empty_declined_ms = Some(crate::now_ms());
    })
}

/// Delete a rule. When `keep_paused` is true, any device exclusively held by this rule
/// is handed over as paused by hand (`by_hand = true`) so the recorder will NOT release it (item 7).
pub fn delete_rule(
    folder: &Path,
    dish_id: &str,
    rule_key: &str,
    keep_paused: bool,
) -> Result<(), String> {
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
        if let Some(ck) = removed_ck {
            let still_held = !holding_rule_keys(&dish.rules, &dish.meta, &ck).is_empty();
            if let Some(own) = dish.ownership.get_mut(&ck) {
                own.rule_keys.retain(|k| k != rule_key);
                if keep_paused && !still_held && own.is_owned_by_rules() {
                    // Item 7: hand over as paused by hand so the recorder never auto-releases it.
                    own.by_hand = true;
                    own.rule_paused = false;
                    own.still_paused = false;
                    own.in_doubt = false;
                    own.list_confirmed = false;
                    own.rule_keys.clear();
                    own.next_retry_ms = None;
                }
            }
        }
        forget_settled(&mut dish.pauses, &dish.rules);
    })
}

/// Hand over all rule-owned pauses across all dishes as paused by hand (`by_hand = true`)
/// so the recorder never auto-releases devices the user chose to keep paused.
pub fn hand_over_rule_paused_to_by_hand(folder: &Path) -> Result<(), String> {
    update_rules(folder, |file| {
        for dish in file.dishes.values_mut() {
            for own in dish.ownership.values_mut() {
                if !own.by_hand && (own.rule_paused || own.in_doubt || own.still_paused) {
                    own.by_hand = true;
                    own.rule_paused = false;
                    own.in_doubt = false;
                    own.still_paused = false;
                    own.rule_keys.clear();
                    own.next_retry_ms = None;
                }
            }
        }
    })
}

/// Item 6 host protection check shared by the recorder and manual pause:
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
        if client_matches_host(client, auto_host) {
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
        || client_matches_host(target, auto_host)
        || config_entry.is_some_and(|c| client_matches_host(c, auto_host));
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

/// Returns true if a `clientConfigs` read is complete enough that an absent target entry
/// genuinely means the device is unblocked (item 3).
fn list_is_complete_for_release(
    before: &Value,
    entries: &[Value],
    live_clients: &[Value],
    saved_configs: &SavedRouterConfigs,
    router_id: &str,
) -> bool {
    if !router_config_is_complete(before) {
        return false;
    }
    let raw_present = matches!(before.get("clientConfigs"), Some(Value::Array(_)));
    if !raw_present || saved_configs.is_unreadable() {
        return false;
    }
    let previous = saved_configs.get(router_id);
    if entries.is_empty()
        && (!previous.is_empty() || live_clients.iter().any(|c| c["blocked"] == true))
    {
        return false;
    }
    find_missing_configs(entries, live_clients, previous).is_empty()
}

/// Returns true if any rule on any dish needs local evaluation right now (schedule boundary,
/// countdown expiry, or due retry). Does NOT fire every 15s for `in_doubt` entries (item 6).
pub fn any_rule_due(folder: &Path, now_ms: f64) -> bool {
    let file = load_rules(folder);
    for dish in file.dishes.values() {
        // Item 9: skip dishes that haven't reported in the last hour.
        if let Some(last) = dish.last_reported_ms
            && now_ms - last > DISH_REPORTED_WITHIN_MS
        {
            continue;
        }
        let awaits_empty = dish.awaits_empty_answer(
            &SavedRouterConfigs::load(Some(folder.to_path_buf())),
            dish.router_id.as_deref().unwrap_or(""),
            now_ms,
        );
        for rule in &dish.rules {
            if let Some(meta) = dish.meta.get(&rule.key()) {
                if !meta.enabled {
                    continue;
                }
                if let Some(until) = meta.snoozed_until_ms {
                    if now_ms >= until {
                        return true;
                    }
                    continue;
                }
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
            if rule.acted_this_cycle && now_ms >= rule.period_end_ms {
                return true;
            }
        }
        for ck in dish.rules.iter().map(|r| r.client_key.as_str()) {
            let holding = holding_rule_keys_at(&dish.rules, &dish.meta, ck, now_ms);
            if holding.is_empty() {
                continue;
            }
            let pause = dish.pauses.get(ck);
            let overridden = pause.is_some_and(|p| p.overridden == Some(true));
            let own = dish.ownership.get(ck);
            let blocked_by_state = own.is_some_and(|o| {
                o.rule_paused
                    || o.by_hand
                    || o.pause_stopped()
                    || o.in_doubt
                    || o.waiting_reconnect
                    || o.next_retry_ms.is_some_and(|next| now_ms < next)
            });
            if dish.router_id.is_some() && !awaits_empty && !overridden && !blocked_by_state {
                return true;
            }
        }
        for own in dish.ownership.values() {
            if let Some(next) = own.next_retry_ms
                && now_ms >= next
            {
                return true;
            }
            if dish.router_id.is_some()
                && !own.by_hand
                && (own.rule_paused || own.still_paused)
                && own.client_id.is_some()
                && own.next_retry_ms.is_none()
                && holding_rule_keys_at(&dish.rules, &dish.meta, &own.client_key, now_ms).is_empty()
            {
                return true;
            }
        }
    }
    false
}

/// There is nothing to retry until something changes.
fn forget_retry(folder: &Path, dish_id: &str, client_key: &str) {
    let _ = update_rules(folder, |f| {
        if let Some(own) = f
            .dishes
            .get_mut(dish_id)
            .and_then(|d| d.ownership.get_mut(client_key))
        {
            own.next_retry_ms = None;
        }
    });
}

/// Evaluate rules for one dish and execute only the router writes actually owed.
///
/// - `fresh_clients`: `Some(clients)` on the 5-minute read (updates data limits, counters,
///   clears `by_hand` when unblocked, and reconciles `in_doubt`).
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
    auto_host_override: Option<&HostNetworkIdentity>,
    sleep_jumped: bool,
) {
    let mut saved_configs = SavedRouterConfigs::load(Some(folder.to_path_buf()));
    // Item 8: perform evaluation and state updates under the rules state lock so concurrent
    // edits made in the app are never clobbered.
    let (
        to_reconcile,
        to_pause,
        to_release,
        live_clients_snapshot,
        reached_notices,
        unpaused_by_hand_cids,
        unpaused_by_hand_keys,
        confirmed_uplook_cids,
    ) = update_rules(folder, |file| {
        let mut unpaused_by_hand_cids: Vec<u64> = Vec::new();
        let mut unpaused_by_hand_keys: Vec<String> = Vec::new();
        let mut confirmed_uplook_cids: Vec<u64> = Vec::new();
        let dish = file.dishes.entry(dish_id.to_owned()).or_default();
        dish.router_id = Some(router_id.to_owned());
        for r in &mut dish.rules {
            if r.allocation_bytes <= 0.0 && r.acted_this_cycle {
                r.acted_this_cycle = false;
            }
        }
        let metered: HashSet<String> = dish.rules.iter().map(|r| r.client_key.clone()).collect();
        dish.counters.retain(|key, _| metered.contains(key));
        let mut readings: Vec<MeterReading> = Vec::new();
        let (joined, oldest) = joined_times(fresh_clients.unwrap_or_default(), now_ms);
        for (key, (rx, tx)) in client_counters(fresh_clients.unwrap_or_default()) {
            if metered.contains(&key) {
                let joined_ms = joined.get(&key).copied();
                let counter = dish.steady_counter(&key, rx, tx);
                counter.advance((rx, tx), joined_ms, oldest, now_ms);
                readings.push(MeterReading {
                    client_key: key,
                    lifetime_rx: counter.total_rx,
                    lifetime_tx: counter.total_tx,
                });
            }
        }

        if let Some(clients) = fresh_clients {
            dish.last_clients = clients.to_vec();
        }

        for meta in dish.meta.values_mut() {
            if meta.snoozed_until_ms.is_some_and(|until| now_ms >= until) {
                meta.snoozed_until_ms = None;
            }
        }

        let enabled_keys: HashSet<String> = dish
            .rules
            .iter()
            .filter(|r| rule_active_at(&dish.meta, &r.key(), now_ms))
            .map(MeterRule::key)
            .collect();

        let (updated_rules, transitions) = evaluate_meters(&dish.rules, &readings, now_ms);
        dish.rules = updated_rules;
        dish.last_eval_ms = Some(now_ms);

        // Treat legacy `confirmed_ms` values written right after `wifiSetConfig`/
        // `wifiGetConfig` (before `list_confirmed` existed) as not yet seen.
        for (ck, pause) in dish.pauses.iter_mut() {
            if pause.state == PauseState::Applied
                && pause.confirmed_ms.is_some()
                && !dish.ownership.get(ck).is_some_and(|o| o.list_confirmed)
            {
                pause.confirmed_ms = None;
            }
        }

        // Protobuf JSON omits false booleans, so a device present in the client read
        // without `blocked: true` is unblocked.
        // - For a rule pause (`PauseState::Applied`), only treat it as unpaused by hand
        //   after an earlier client read showed `blocked: true` (`blocks_landed` sets
        //   `confirmed_ms` + `list_confirmed`, then a later read triggers `released_by_hand`).
        //   Until then, keep `rule_paused` so a lagging client list cannot strand the device.
        // - When no rule holds it, leave release verification to `wifiGetConfig` (item 3).
        // - For a manual/Starlink-app pause (`by_hand`), clear `by_hand` once unblocked.
        if let Some(clients) = fresh_clients {
            let mut blocked_map: HashMap<String, bool> = HashMap::new();
            for client in clients {
                let ck = usage_key(client["clientId"].as_u64(), client["macAddress"].as_str());
                let is_blocked = client["blocked"] == true;
                blocked_map
                    .entry(ck)
                    .and_modify(|v| *v |= is_blocked)
                    .or_insert(is_blocked);
            }

            for ck in blocks_landed(&dish.pauses, &blocked_map) {
                if let Some(pause) = dish.pauses.get_mut(&ck) {
                    pause.confirmed_ms = Some(now_ms);
                }
                let own = dish
                    .ownership
                    .entry(ck.clone())
                    .or_insert_with(|| PauseOwnership {
                        client_key: ck.clone(),
                        ..Default::default()
                    });
                own.list_confirmed = true;
            }

            for ck in released_by_hand(&dish.pauses, &blocked_map) {
                let held = holding_rule_keys(&dish.rules, &dish.meta, &ck);
                if !held.is_empty()
                    && let Some(own) = dish.ownership.get_mut(&ck)
                    && own.rule_paused
                    && !own.in_doubt
                {
                    if let Some(cid) = own.client_id {
                        unpaused_by_hand_cids.push(cid);
                    }
                    unpaused_by_hand_keys.push(ck.clone());
                    own.by_hand = false;
                    own.rule_paused = false;
                    own.still_paused = false;
                    own.in_doubt = false;
                    own.list_confirmed = false;
                    own.rule_keys.clear();
                    own.pause_attempts = 0;
                    own.release_attempts = 0;
                    own.next_retry_ms = None;
                    own.last_error = None;
                    own.notified_pause_stopped = false;
                    own.notified_release_stuck = false;
                    note_pause(
                        &mut dish.pauses,
                        DevicePause {
                            client_key: ck.clone(),
                            state: PauseState::None,
                            checked_ms: Some(now_ms),
                            attempted: None,
                            error: None,
                            confirmed_ms: None,
                            overridden: Some(true),
                        },
                    );
                }
            }

            for (ck, &is_blocked) in &blocked_map {
                if is_blocked {
                    continue;
                }
                let held = holding_rule_keys(&dish.rules, &dish.meta, ck);
                if let Some(own) = dish.ownership.get_mut(ck)
                    && own.by_hand
                {
                    own.by_hand = false;
                    own.rule_paused = false;
                    own.still_paused = false;
                    own.in_doubt = false;
                    own.list_confirmed = false;
                    own.rule_keys.clear();
                    own.pause_attempts = 0;
                    own.release_attempts = 0;
                    own.next_retry_ms = None;
                    own.last_error = None;
                    own.notified_pause_stopped = false;
                    own.notified_release_stuck = false;
                    if !held.is_empty() {
                        note_pause(
                            &mut dish.pauses,
                            DevicePause {
                                client_key: ck.clone(),
                                state: PauseState::None,
                                checked_ms: Some(now_ms),
                                attempted: None,
                                error: None,
                                confirmed_ms: None,
                                overridden: Some(true),
                            },
                        );
                    } else {
                        dish.pauses.shift_remove(ck);
                    }
                }
            }
        }

        let enabled_rules: Vec<MeterRule> = dish
            .rules
            .iter()
            .filter(|r| enabled_keys.contains(&r.key()))
            .cloned()
            .collect();
        clear_settled_overrides(&mut dish.pauses, &enabled_rules);
        let waits_for_answer = dish.awaits_empty_answer(&saved_configs, router_id, now_ms);

        let mut notices: Vec<(String, String, String)> = Vec::new();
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
            let key = format!("rule-reached-{dish_id}-{}-{:.0}", tr.rule.key(), tr.at_ms);
            notices.push((key, title, body));
        }

        let mut candidate_keys: HashSet<String> = dish
            .rules
            .iter()
            .filter(|r| enabled_keys.contains(&r.key()))
            .map(|r| r.client_key.clone())
            .collect();
        candidate_keys.extend(dish.ownership.keys().cloned());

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

            // Item 4 & 6: crash recovery. Only reconcile on the 5-minute read or when retry is due
            // (never every 15 seconds while the router is not answering).
            // The client list settles it without another read, when it shows the pause.
            let seen_blocked = fresh_clients.into_iter().flatten().any(|c| {
                c["blocked"] == true
                    && usage_key(c["clientId"].as_u64(), c["macAddress"].as_str()) == ck
            });
            if own.in_doubt && seen_blocked {
                own.pause_took_effect();
                own.list_confirmed = true;
                if let Some(cid) = own.client_id {
                    confirmed_uplook_cids.push(cid);
                }
                note_pause(&mut dish.pauses, applied(&ck, now_ms, Some(now_ms)));
            }
            if own.in_doubt {
                let due = fresh_clients.is_some()
                    || sleep_jumped
                    || own.next_retry_ms.is_some_and(|t| now_ms >= t);
                if due {
                    to_reconcile.push(ck.clone());
                }
                continue;
            }

            // A retry left standing with nothing to retry would be due for ever.
            if own.by_hand {
                own.next_retry_ms = None;
                continue;
            }

            let retry_ready = sleep_jumped || own.next_retry_ms.is_none_or(|t| now_ms >= t);

            if !holding.is_empty() && !overridden {
                if own.rule_paused {
                    own.rule_keys = holding;
                    own.waiting_reconnect = false;
                    own.still_paused = false;
                    own.release_attempts = 0;
                    own.notified_release_stuck = false;
                    own.last_error = None;
                    own.next_retry_ms = None;
                    continue;
                }
                if own.pause_stopped() || waits_for_answer {
                    own.next_retry_ms = None;
                    continue;
                }
                if retry_ready {
                    to_pause.push((ck.clone(), holding));
                }
            } else if holding.is_empty() && (own.rule_paused || own.still_paused) {
                if retry_ready {
                    to_release.push(ck.clone());
                }
            } else if holding.is_empty() {
                own.rule_keys.clear();
                own.waiting_reconnect = false;
                own.pause_attempts = 0;
                own.notified_pause_stopped = false;
                own.next_retry_ms = None;
            } else {
                own.next_retry_ms = None;
            }
        }

        let live_snapshot = fresh_clients
            .map(<[Value]>::to_vec)
            .unwrap_or_else(|| dish.last_clients.clone());
        (
            to_reconcile,
            to_pause,
            to_release,
            live_snapshot,
            notices,
            unpaused_by_hand_cids,
            unpaused_by_hand_keys,
            confirmed_uplook_cids,
        )
    })
    .unwrap_or_default();

    for (key, title, body) in reached_notices {
        if let Some(store) = store
            && store.noted(&key).ok().flatten().is_none()
        {
            let _ = store.note(&key, "1");
            notify::rule_notice(&title, &body);
        }
    }

    for cid in confirmed_uplook_cids {
        saved_configs.record_uplook_pause(router_id, cid);
    }
    for cid in unpaused_by_hand_cids {
        saved_configs.remove_uplook_pause(router_id, cid);
    }
    for ck in unpaused_by_hand_keys {
        log_rule_event(
            store,
            folder,
            dish_id,
            &ck,
            now_ms,
            "unpaused_by_hand",
            "Unpaused in Starlink app while rule was active",
        );
    }

    // 1. Crash recovery (`in_doubt` entries): read real router config first.
    // Item 3: if target entry is absent AND the list is missing/empty/shortened, treat state as UNKNOWN.
    if !to_reconcile.is_empty() {
        match account.router_config(router_id) {
            Ok(cfg) => {
                saved_configs.reload();
                let entries = cfg["clientConfigs"].as_array().cloned().unwrap_or_default();
                let complete = list_is_complete_for_release(
                    &cfg,
                    &entries,
                    &live_clients_snapshot,
                    &saved_configs,
                    router_id,
                );
                let mut cleared_uplook_cids: Vec<u64> = Vec::new();
                let mut recorded_uplook_cids: Vec<u64> = Vec::new();
                let mut notify_stuck: Vec<String> = Vec::new();
                let _ = update_rules(folder, |f| {
                    let Some(d) = f.dishes.get_mut(dish_id) else {
                        return;
                    };
                    for ck in &to_reconcile {
                        if let Some(own) = d.ownership.get_mut(ck) {
                            let cid = own.client_id;
                            let empty_uplook_only = saved_configs.empty_means_only_uplook_unpaused(
                                router_id,
                                cid,
                                &cfg,
                                &entries,
                                &live_clients_snapshot,
                            );
                            let entry = entries.iter().find(|e| {
                                cid.is_some() && e["clientId"].as_u64() == cid
                                    || own.mac_address.as_deref().is_some_and(|m| {
                                        e["macAddress"]
                                            .as_str()
                                            .is_some_and(|em| em.eq_ignore_ascii_case(m))
                                    })
                            });
                            match entry {
                                Some(e) if is_permanently_blocked(e) => {
                                    own.pause_took_effect();
                                    // The rule may have ended meanwhile.
                                    own.next_retry_ms = Some(now_ms);
                                    if let Some(cid) = cid {
                                        recorded_uplook_cids.push(cid);
                                    }
                                    note_pause(&mut d.pauses, applied(ck, now_ms, None));
                                }
                                Some(_) => {
                                    own.in_doubt = false;
                                    own.rule_paused = false;
                                    own.still_paused = false;
                                    own.list_confirmed = false;
                                    own.rule_keys.clear();
                                    // It did not take. Attempts still count.
                                    own.next_retry_ms = Some(now_ms);
                                    d.pauses.shift_remove(ck);
                                }
                                None if complete || empty_uplook_only => {
                                    let held = holding_rule_keys(&d.rules, &d.meta, ck);
                                    if empty_uplook_only && let Some(cid) = cid {
                                        cleared_uplook_cids.push(cid);
                                    }
                                    if let Some(own) = d.ownership.get_mut(ck) {
                                        own.in_doubt = false;
                                        own.rule_paused = false;
                                        own.still_paused = false;
                                        own.list_confirmed = false;
                                        own.rule_keys.clear();
                                        own.release_attempts = 0;
                                        own.next_retry_ms = Some(now_ms);
                                        own.notified_release_stuck = false;
                                        if empty_uplook_only || held.is_empty() {
                                            own.pause_attempts = 0;
                                            own.last_error = None;
                                            own.notified_pause_stopped = false;
                                        }
                                    }
                                    if empty_uplook_only && !held.is_empty() {
                                        note_pause(
                                            &mut d.pauses,
                                            DevicePause {
                                                client_key: ck.clone(),
                                                state: PauseState::None,
                                                checked_ms: Some(now_ms),
                                                attempted: None,
                                                error: None,
                                                confirmed_ms: None,
                                                overridden: Some(true),
                                            },
                                        );
                                    } else {
                                        d.pauses.shift_remove(ck);
                                    }
                                }
                                None => {
                                    // Item 3: missing/empty/shortened list -> UNKNOWN, NOT "released"!
                                    if let Some(own) = d.ownership.get_mut(ck) {
                                        own.still_paused = true;
                                        own.release_attempts =
                                            own.release_attempts.saturating_add(1);
                                        own.last_attempt_ms = Some(now_ms);
                                        own.next_retry_ms = Some(next_release_retry_ms(
                                            now_ms,
                                            own.release_attempts,
                                        ));
                                        own.last_error = Some(
                                            "Router's device list was incomplete, so Uplook couldn't confirm whether this device is still paused."
                                                .into(),
                                        );
                                        if !own.notified_release_stuck {
                                            own.notified_release_stuck = true;
                                            notify_stuck.push(if own.label.is_empty() {
                                                ck.clone()
                                            } else {
                                                own.label.clone()
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    }
                });
                for cid in recorded_uplook_cids {
                    saved_configs.record_uplook_pause(router_id, cid);
                }
                for cid in cleared_uplook_cids {
                    saved_configs.remove_uplook_pause(router_id, cid);
                }
                for lbl in notify_stuck {
                    notify::rule_notice(
                        &format!("{lbl} may still be paused"),
                        "Router's device list was incomplete. Uplook will check again automatically.",
                    );
                }
            }
            Err(err) if err.is_transient() => {
                // Item 2 & 6: unreachable dish does NOT count as failure and waits 5m (not 15s!).
                let _ = update_rules(folder, |f| {
                    if let Some(d) = f.dishes.get_mut(dish_id) {
                        for ck in &to_reconcile {
                            if let Some(own) = d.ownership.get_mut(ck) {
                                own.last_attempt_ms = Some(now_ms);
                                own.next_retry_ms = Some(now_ms + PAUSE_RETRY_MS);
                            }
                        }
                    }
                });
            }
            Err(_) => {
                // Item 6: wait 5m before checking again instead of polling every 15s.
                let _ = update_rules(folder, |f| {
                    if let Some(d) = f.dishes.get_mut(dish_id) {
                        for ck in &to_reconcile {
                            if let Some(own) = d.ownership.get_mut(ck) {
                                own.last_attempt_ms = Some(now_ms);
                                own.next_retry_ms = Some(now_ms + PAUSE_RETRY_MS);
                            }
                        }
                    }
                });
            }
        }
    }

    // 2. Execute owed pauses (saves "about to pause" BEFORE sending — item 4!).
    for (ck, _holding) in to_pause {
        let client = live_clients_snapshot
            .iter()
            .find(|c| usage_key(c["clientId"].as_u64(), c["macAddress"].as_str()) == ck);
        let Some(client) = client else {
            let _ = update_rules(folder, |f| {
                if let Some(own) = f
                    .dishes
                    .get_mut(dish_id)
                    .and_then(|d| d.ownership.get_mut(&ck))
                {
                    own.waiting_reconnect = true;
                    own.next_retry_ms = None;
                }
            });
            continue;
        };
        let Some(client_id) = client["clientId"].as_u64() else {
            forget_retry(folder, dish_id, &ck);
            continue;
        };
        // Already blocked by hand in the Starlink app (item 5: never claim ownership!).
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
                        own.next_retry_ms = None;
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
            live_clients: &'a [Value],
            fresh_clients: bool,
            target: &'a Value,
            auto_host_override: Option<&'a HostNetworkIdentity>,
            now_ms: f64,
        }

        impl WriteHooks for RulePauseHooks<'_> {
            fn settled(&mut self, before: &Value, _saved: &mut SavedRouterConfigs) -> Settled {
                let none = Vec::new();
                let entries = before["clientConfigs"].as_array().unwrap_or(&none);
                if entries
                    .iter()
                    .find(|e| e["clientId"].as_u64() == Some(self.client_id))
                    .is_some_and(is_permanently_blocked)
                {
                    return Settled::Yes;
                }
                Settled::No
            }

            fn still_valid(&self) -> Result<(), String> {
                Ok(())
            }

            fn check_host(&self, config_entry: Option<&Value>) -> Result<(), String> {
                // Items 1 & 2: detect fresh host identity right before every pause and
                // read existing This Mac pick + joins directly from device-prefs.json!
                let fresh_host = self
                    .auto_host_override
                    .cloned()
                    .unwrap_or_else(detect_host_identity);
                let dish_rules = load_rules(self.folder)
                    .dishes
                    .get(self.dish_id)
                    .cloned()
                    .unwrap_or_default();
                let (chosen_host, joined) =
                    effective_host_context(self.folder, self.dish_id, &dish_rules)?;
                if dish_rules.host_recheck_after_subnet {
                    let recognized = self.fresh_clients
                        && self.live_clients.iter().any(|c| {
                            let ck = usage_key(c["clientId"].as_u64(), c["macAddress"].as_str());
                            client_matches_host(c, &fresh_host)
                                || chosen_host.as_deref().is_some_and(|ch| ch == ck)
                        });
                    if recognized {
                        clear_subnet_recheck(self.folder, self.dish_id);
                    } else {
                        return Err(
                            "Subnet changed — check Network to confirm Uplook still recognizes this computer before rules can pause devices."
                                .into(),
                        );
                    }
                }
                check_host_for_pause(
                    self.live_clients,
                    self.target,
                    self.client_key,
                    config_entry,
                    chosen_host.as_deref(),
                    &joined,
                    &fresh_host,
                )
            }

            fn before_send(&mut self) -> Result<(), String> {
                // Item 4: persist "this rule is about to pause this device" BEFORE sending!
                let proceed = update_rules(self.folder, |f| {
                    let d = f.dishes.entry(self.dish_id.to_owned()).or_default();
                    let fresh_holding =
                        holding_rule_keys_at(&d.rules, &d.meta, self.client_key, self.now_ms);
                    let overridden =
                        d.pauses.get(self.client_key).and_then(|p| p.overridden) == Some(true);
                    let existing = d.ownership.get(self.client_key);
                    let by_hand = existing.is_some_and(|o| o.by_hand);
                    let already_paused = existing.is_some_and(|o| o.rule_paused);
                    if fresh_holding.is_empty() || overridden || by_hand || already_paused {
                        return false;
                    }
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
                    own.rule_keys = fresh_holding;
                    own.by_hand = false;
                    own.in_doubt = true;
                    own.list_confirmed = false;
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
                    true
                })?;
                if !proceed {
                    return Err(RULE_ABORTED.into());
                }
                Ok(())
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
            live_clients: &live_clients_snapshot,
            fresh_clients: fresh_clients.is_some(),
            target: client,
            auto_host_override,
            now_ms,
        };
        let outcome = execute_device_write(account, &mut saved_configs, &req, &mut hooks);
        match outcome {
            DeviceWriteOutcome::Confirmed { .. }
            | DeviceWriteOutcome::ConfirmedWithWarning { .. } => {
                let _ = update_rules(folder, |f| {
                    if let Some(d) = f.dishes.get_mut(dish_id) {
                        d.needs_empty_confirm = false;
                        d.empty_confirm_router_id = None;
                        d.notified_empty_confirm = false;
                        d.empty_declined_ms = None;
                        if let Some(own) = d.ownership.get_mut(&ck) {
                            own.in_doubt = false;
                            own.rule_paused = true;
                            own.still_paused = false;
                            own.list_confirmed = false;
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
                                confirmed_ms: None,
                                overridden: None,
                            },
                        );
                    }
                });
                // Item 10: notify on every pause (including schedule pauses)!
                notify::rule_notice(
                    &format!("{label} paused"),
                    "A network rule paused this device.",
                );
                log_rule_event(
                    store,
                    folder,
                    dish_id,
                    &ck,
                    now_ms,
                    "paused",
                    "Paused by network rule",
                );
            }
            DeviceWriteOutcome::NeedsConfirmEmpty { .. } => {
                // Ask the user once per router on the Rules page instead of burning attempts,
                // and send one notification so it isn't missed while Uplook is closed.
                let mut should_notify = false;
                let _ = update_rules(folder, |f| {
                    if let Some(d) = f.dishes.get_mut(dish_id) {
                        d.needs_empty_confirm = true;
                        d.empty_confirm_router_id = Some(router_id.to_owned());
                        if !d.notified_empty_confirm {
                            d.notified_empty_confirm = true;
                            should_notify = true;
                        }
                        if let Some(own) = d.ownership.get_mut(&ck) {
                            own.in_doubt = false;
                            own.last_attempt_ms = Some(now_ms);
                            own.next_retry_ms = Some(now_ms + PAUSE_RETRY_MS);
                            own.last_error = Some(
                                "Waiting for your answer about this router's saved device settings."
                                    .into(),
                            );
                        }
                    }
                });
                if should_notify {
                    notify::rule_notice(
                        "Network rule waiting for your answer",
                        "Open Rules to confirm whether any device on this router has been renamed, paused or given a schedule.",
                    );
                }
            }
            // It may have worked. Ownership stays, so that the device is let go when the
            // rule ends, and the next look at the router settles it.
            DeviceWriteOutcome::Unconfirmed { message, .. } => {
                let _ = update_rules(folder, |f| {
                    if let Some(own) = f
                        .dishes
                        .get_mut(dish_id)
                        .and_then(|d| d.ownership.get_mut(&ck))
                    {
                        own.last_error = Some(message);
                        own.last_attempt_ms = Some(now_ms);
                        own.next_retry_ms = Some(now_ms + PAUSE_RETRY_MS);
                    }
                });
            }
            // Item 2: an unreachable dish does NOT count as a failed try, nor does an
            // expired login. Nothing was sent.
            DeviceWriteOutcome::Unreachable { .. } | DeviceWriteOutcome::SignedOut => {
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
            DeviceWriteOutcome::AlreadySet => {
                let _ = update_rules(folder, |f| {
                    if let Some(d) = f.dishes.get_mut(dish_id) {
                        let own = d
                            .ownership
                            .entry(ck.clone())
                            .or_insert_with(|| PauseOwnership {
                                client_key: ck.clone(),
                                client_id: Some(client_id),
                                label: label.clone(),
                                mac_address: mac.clone(),
                                ..Default::default()
                            });
                        own.by_hand = true;
                        own.waiting_reconnect = false;
                        own.next_retry_ms = None;
                        own.in_doubt = false;
                    }
                });
            }
            DeviceWriteOutcome::Failed { ref message, .. } if message == RULE_ABORTED => {}
            other => {
                // The router can be slow to show a change it took, so a check that does not
                // show it leaves the doubt standing until the next look.
                let may_have_worked = matches!(other, DeviceWriteOutcome::NoEffect { .. });
                let err_msg = match other {
                    DeviceWriteOutcome::Failed { message, .. }
                    | DeviceWriteOutcome::NoEffect { message }
                    | DeviceWriteOutcome::NeedsConfirmMissing { message, .. } => message,
                    _ => "Couldn't pause device.".into(),
                };
                let mut should_notify = false;
                let _ = update_rules(folder, |f| {
                    if let Some(d) = f.dishes.get_mut(dish_id) {
                        if let Some(own) = d.ownership.get_mut(&ck) {
                            own.in_doubt = may_have_worked;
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
                    log_rule_event(
                        store,
                        folder,
                        dish_id,
                        &ck,
                        now_ms,
                        "pause_stopped",
                        PAUSE_STOPPED_MESSAGE,
                    );
                }
            }
        }
    }

    // 3. Execute owed releases (item 1: NEVER stops retrying! 5m x 3, then hourly forever!
    // Item 3: missing/empty/shortened list is UNKNOWN, NOT "already released"!).
    for ck in to_release {
        let own = load_rules(folder)
            .dishes
            .get(dish_id)
            .and_then(|d| d.ownership.get(&ck))
            .cloned();
        let Some(own) = own else { continue };
        let Some(client_id) = own.client_id else {
            forget_retry(folder, dish_id, &ck);
            continue;
        };
        let label = if own.label.is_empty() {
            ck.clone()
        } else {
            own.label.clone()
        };

        let live_stub = live_clients_snapshot
            .iter()
            .find(|c| c["clientId"].as_u64() == Some(client_id))
            .cloned()
            .unwrap_or_else(|| {
                serde_json::json!({
                    "clientId": client_id,
                    "macAddress": own.mac_address.as_deref().unwrap_or(""),
                    "givenName": own.label,
                })
            });

        struct ReleaseHooks<'a> {
            folder: &'a Path,
            dish_id: &'a str,
            client_key: &'a str,
            now_ms: f64,
            router_id: &'a str,
            client_id: u64,
            live_clients: &'a [Value],
            /// The user unpaused it, on a router that keeps nothing else.
            by_user: bool,
        }
        impl WriteHooks for ReleaseHooks<'_> {
            fn settled(&mut self, before: &Value, saved: &mut SavedRouterConfigs) -> Settled {
                let none = Vec::new();
                let entries = before["clientConfigs"].as_array().unwrap_or(&none);
                let entry = entries
                    .iter()
                    .find(|e| e["clientId"].as_u64() == Some(self.client_id));
                if let Some(entry) = entry {
                    return if is_permanently_blocked(entry) {
                        Settled::No
                    } else {
                        Settled::Yes
                    };
                }
                let (router, live) = (self.router_id, self.live_clients);
                if saved.empty_means_only_uplook_unpaused(
                    router,
                    Some(self.client_id),
                    before,
                    entries,
                    live,
                ) {
                    saved.remove_uplook_pause(router, self.client_id);
                    self.by_user = true;
                    return Settled::Yes;
                }
                // Item 3: gone from a list that was cut short is not the same as unpaused.
                if list_is_complete_for_release(before, entries, live, saved, router) {
                    Settled::Yes
                } else {
                    Settled::Unknown(
                        "The router's device list was missing or incomplete, so Uplook couldn't confirm release."
                            .into(),
                    )
                }
            }
            fn still_valid(&self) -> Result<(), String> {
                let rules_file = load_rules(self.folder);
                let Some(d) = rules_file.dishes.get(self.dish_id) else {
                    return Err(RULE_ABORTED.into());
                };
                let Some(own) = d.ownership.get(self.client_key) else {
                    return Err(RULE_ABORTED.into());
                };
                if own.by_hand
                    || !own.is_owned_by_rules()
                    || !holding_rule_keys_at(&d.rules, &d.meta, self.client_key, self.now_ms)
                        .is_empty()
                {
                    return Err(RULE_ABORTED.into());
                }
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
        let mut hooks = ReleaseHooks {
            folder,
            dish_id,
            client_key: &ck,
            now_ms,
            router_id,
            client_id,
            live_clients: &live_clients_snapshot,
            by_user: false,
        };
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
                            o.list_confirmed = false;
                            o.rule_keys.clear();
                            o.release_attempts = 0;
                            o.next_retry_ms = None;
                            o.last_error = None;
                            o.notified_release_stuck = false;
                        }
                        d.pauses.shift_remove(&ck);
                    }
                });
                // Item 10: notify on every release!
                notify::rule_notice(
                    &format!("{label} unpaused"),
                    "No rule holds this device anymore.",
                );
                log_rule_event(
                    store,
                    folder,
                    dish_id,
                    &ck,
                    now_ms,
                    "released",
                    "Unpaused after rule ended",
                );
            }
            DeviceWriteOutcome::AlreadySet => {
                let _ = update_rules(folder, |f| {
                    let Some(d) = f.dishes.get_mut(dish_id) else {
                        return;
                    };
                    let held = holding_rule_keys(&d.rules, &d.meta, &ck);
                    if let Some(o) = d.ownership.get_mut(&ck) {
                        o.rule_paused = false;
                        o.still_paused = false;
                        o.in_doubt = false;
                        o.list_confirmed = false;
                        o.rule_keys.clear();
                        o.pause_attempts = 0;
                        o.release_attempts = 0;
                        o.next_retry_ms = None;
                        o.last_error = None;
                        o.notified_pause_stopped = false;
                        o.notified_release_stuck = false;
                    }
                    if hooks.by_user && !held.is_empty() {
                        note_pause(
                            &mut d.pauses,
                            DevicePause {
                                client_key: ck.clone(),
                                state: PauseState::None,
                                checked_ms: Some(now_ms),
                                attempted: None,
                                error: None,
                                confirmed_ms: None,
                                overridden: Some(true),
                            },
                        );
                    } else {
                        d.pauses.shift_remove(&ck);
                    }
                });
            }
            // Item 2: none of these counts as a failed try. It is still ours to release.
            DeviceWriteOutcome::Unreachable { .. }
            | DeviceWriteOutcome::Unconfirmed { .. }
            | DeviceWriteOutcome::SignedOut => {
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
            DeviceWriteOutcome::Failed { ref message, .. } if message == RULE_ABORTED => {}
            other => {
                let err_msg = match other {
                    DeviceWriteOutcome::Failed { message, .. }
                    | DeviceWriteOutcome::NoEffect { message }
                    | DeviceWriteOutcome::NeedsConfirmEmpty { message, .. }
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
                    log_rule_event(
                        store,
                        folder,
                        dish_id,
                        &ck,
                        now_ms,
                        "release_failed",
                        "Couldn't unpause automatically; will keep retrying",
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

        struct BatchReleaseHooks<'a> {
            router_id: &'a str,
            client_id: u64,
            live_clients: &'a [Value],
        }
        impl WriteHooks for BatchReleaseHooks<'_> {
            fn settled(&mut self, before: &Value, saved: &mut SavedRouterConfigs) -> Settled {
                let none = Vec::new();
                let entries = before["clientConfigs"].as_array().unwrap_or(&none);
                let entry = entries
                    .iter()
                    .find(|e| e["clientId"].as_u64() == Some(self.client_id));
                if let Some(entry) = entry {
                    return if is_permanently_blocked(entry) {
                        Settled::No
                    } else {
                        Settled::Yes
                    };
                }
                let (router, live) = (self.router_id, self.live_clients);
                if saved.empty_means_only_uplook_unpaused(
                    router,
                    Some(self.client_id),
                    before,
                    entries,
                    live,
                ) {
                    saved.remove_uplook_pause(router, self.client_id);
                    return Settled::Yes;
                }
                if list_is_complete_for_release(before, entries, live, saved, router) {
                    Settled::Yes
                } else {
                    Settled::Unknown(
                        "The router's device list was missing or incomplete, so Uplook couldn't confirm release."
                            .into(),
                    )
                }
            }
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
        let mut hooks = BatchReleaseHooks {
            router_id,
            client_id,
            live_clients: &live_clients,
        };
        match execute_device_write(account, &mut saved_configs, &req, &mut hooks) {
            DeviceWriteOutcome::Confirmed { .. }
            | DeviceWriteOutcome::ConfirmedWithWarning { .. }
            | DeviceWriteOutcome::AlreadySet => {
                result.released.push(dev.label.clone());
                let _ = update_rules(folder, |f| {
                    if let Some(d) = f.dishes.get_mut(&dev.dish_id) {
                        if let Some(o) = d.ownership.get_mut(&dev.client_key) {
                            o.rule_paused = false;
                            o.still_paused = false;
                            o.in_doubt = false;
                            o.list_confirmed = false;
                            o.rule_keys.clear();
                            o.release_attempts = 0;
                            o.next_retry_ms = None;
                            o.last_error = None;
                            o.notified_release_stuck = false;
                        }
                        if holding_rule_keys(&d.rules, &d.meta, &dev.client_key).is_empty() {
                            d.pauses.shift_remove(&dev.client_key);
                        } else {
                            note_pause(
                                &mut d.pauses,
                                DevicePause {
                                    client_key: dev.client_key.clone(),
                                    state: PauseState::None,
                                    checked_ms: Some(crate::now_ms()),
                                    attempted: None,
                                    error: None,
                                    confirmed_ms: None,
                                    overridden: Some(true),
                                },
                            );
                        }
                    }
                });
            }
            other => {
                let why = match other {
                    DeviceWriteOutcome::Failed { message, .. }
                    | DeviceWriteOutcome::Unreachable { message, .. }
                    | DeviceWriteOutcome::Unconfirmed { message, .. }
                    | DeviceWriteOutcome::NoEffect { message }
                    | DeviceWriteOutcome::NeedsConfirmEmpty { message, .. }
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

/// Evaluate all active dishes' schedules/countdowns/retries in the background recorder's 15s tick.
/// Only talks to the router when a rule actually needs to pause, release, or retry (items 7 & 8).
/// Never talks to dishes that haven't reported in the last hour (item 9).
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
        .filter(|(_, dish)| {
            // Item 9: skip dishes quiet for > 1 hour.
            dish.last_reported_ms
                .is_none_or(|last| now_ms - last <= DISH_REPORTED_WITHIN_MS)
        })
        .filter_map(|(dish_id, dish)| Some((dish_id.clone(), dish.router_id.clone()?)))
        .collect();
    if targets.is_empty() {
        return;
    }
    for (dish_id, router_id) in targets {
        evaluate_and_apply_dish(
            account,
            Some(store),
            folder,
            &dish_id,
            &router_id,
            None,
            now_ms,
            None,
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
