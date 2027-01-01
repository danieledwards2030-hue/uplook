//! Dish configuration parsing, UTC↔local sleep schedule conversion, saved config cache
//! (used by the background recorder without adding any periodic request), and sleep-window
//! suppression for offline alerts.

use crate::FileCache;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{LazyLock, Mutex, PoisonError};
use uplook_cloud::SnowMeltMode;

pub const DISH_CONFIGS_FILE: &str = "dish-configs.json";
const DISH_CONFIGS_LOCK_FILE: &str = "dish-configs.lock";
const PENDING_REBOOTS_LOCK_FILE: &str = "pending-reboots.lock";
/// After a scheduled wake time, wait this long before alerting that the dish is offline.
pub const WAKE_GRACE_MS: f64 = 15.0 * 60_000.0;
pub const WAKE_GRACE_MINUTES: u32 = 15;
/// Saved dish config older than this is flagged as potentially out of date.
pub const STALE_CONFIG_MS: f64 = 7.0 * 86_400_000.0;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DishConfigState {
    #[serde(default = "default_snow_melt")]
    pub snow_melt_mode: String,
    #[serde(default)]
    pub power_save_mode: bool,
    /// UTC minutes after midnight (0..=1439). Omitted in proto3 JSON means 0 (midnight UTC).
    #[serde(default)]
    pub power_save_start_minutes: u32,
    /// Duration in minutes (1..=1440 when active; 0 means unset/default).
    #[serde(default)]
    pub power_save_duration_minutes: u32,
    /// Software update window midpoint hour (3, 9, 15, 21; 0 falls in the Overnight window).
    #[serde(default)]
    pub swupdate_reboot_hour: u32,
    #[serde(default)]
    pub swupdate_three_day_deferral_enabled: bool,
}

fn default_snow_melt() -> String {
    SnowMeltMode::Auto.as_proto_str().to_owned()
}

impl DishConfigState {
    pub fn snow_melt(&self) -> SnowMeltMode {
        match self.snow_melt_mode.as_str() {
            "ALWAYS_ON" => SnowMeltMode::AlwaysOn,
            "ALWAYS_OFF" => SnowMeltMode::AlwaysOff,
            _ => SnowMeltMode::Auto,
        }
    }

    pub fn set_snow_melt(&mut self, mode: SnowMeltMode) {
        self.snow_melt_mode = mode.as_proto_str().to_owned();
    }
}

/// Parse a `dishConfig` proto3 JSON object into [`DishConfigState`].
/// Returns `None` if `raw` is not an object (i.e. read failed / missing).
/// When `raw` is an object, missing fields take their proto3 default (`AUTO`, `false`, `0`).
/// Notably, a missing `powerSaveStartMinutes` means `0` (midnight UTC), NOT "unset".
pub fn parse_dish_config(raw: &Value) -> Option<DishConfigState> {
    if !raw.is_object() {
        return None;
    }
    let snow_melt_mode = match raw.get("snowMeltMode") {
        Some(Value::String(s)) => match s.as_str() {
            "ALWAYS_ON" => "ALWAYS_ON",
            "ALWAYS_OFF" => "ALWAYS_OFF",
            _ => "AUTO",
        },
        Some(Value::Number(n)) => match n.as_u64() {
            Some(1) => "ALWAYS_ON",
            Some(2) => "ALWAYS_OFF",
            _ => "AUTO",
        },
        _ => "AUTO",
    }
    .to_owned();

    let power_save_mode = raw["powerSaveMode"] == true;
    let power_save_start_minutes = raw_u32(raw, "powerSaveStartMinutes").unwrap_or(0) % 1440;
    let power_save_duration_minutes = raw_u32(raw, "powerSaveDurationMinutes").unwrap_or(0);
    let swupdate_reboot_hour = raw_u32(raw, "swupdateRebootHour").unwrap_or(0);
    let swupdate_three_day_deferral_enabled = raw["swupdateThreeDayDeferralEnabled"] == true;

    Some(DishConfigState {
        snow_melt_mode,
        power_save_mode,
        power_save_start_minutes,
        power_save_duration_minutes,
        swupdate_reboot_hour,
        swupdate_three_day_deferral_enabled,
    })
}

fn raw_u32(raw: &Value, key: &str) -> Option<u32> {
    raw.get(key)
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
        .and_then(|n| u32::try_from(n).ok())
}

/// Local timezone offset from UTC in minutes at the given epoch timestamp (ms).
pub fn utc_offset_minutes_at(ms: i64) -> i32 {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|dt| {
            let local = dt.with_timezone(&chrono::Local);
            chrono::Offset::fix(local.offset()).local_minus_utc() / 60
        })
        .unwrap_or(0)
}

/// Convert UTC minutes after midnight (0..=1439) to local minutes after midnight (0..=1439).
pub fn utc_to_local_minutes(utc_min: u32, offset_min: i32) -> u32 {
    (utc_min as i32 + offset_min).rem_euclid(1440) as u32
}

/// Convert local minutes after midnight (0..=1439) to UTC minutes after midnight (0..=1439).
pub fn local_to_utc_minutes(local_min: u32, offset_min: i32) -> u32 {
    (local_min as i32 - offset_min).rem_euclid(1440) as u32
}

/// Format minutes after midnight (0..=1439) as 12-hour clock text (e.g. `"6:00 AM"`).
pub fn format_minutes_12h(minutes: u32) -> String {
    let m = minutes % 1440;
    let h24 = m / 60;
    let min = m % 60;
    let (h12, suffix) = match h24 {
        0 => (12, "AM"),
        1..=11 => (h24, "AM"),
        12 => (12, "PM"),
        _ => (h24 - 12, "PM"),
    };
    format!("{h12}:{min:02} {suffix}")
}

/// Format minutes after midnight (0..=1439) as `HH:MM`.
pub fn format_minutes_24h(minutes: u32) -> String {
    let m = minutes % 1440;
    format!("{:02}:{:02}", m / 60, m % 60)
}

/// Parse `HH:MM` (24-hour) into minutes after midnight (0..=1439).
pub fn parse_hhmm(text: &str) -> Option<u32> {
    let (h, m) = text.trim().split_once(':')?;
    let hh: u32 = h.trim().parse().ok()?;
    let mm: u32 = m.trim().parse().ok()?;
    if hh < 24 && mm < 60 {
        Some(hh * 60 + mm)
    } else {
        None
    }
}

/// Format a sleep duration in minutes cleanly (e.g. `"6 h"`, `"6 h 30 min"`, `"45 min"`).
pub fn format_sleep_length(minutes: u32) -> String {
    let h = minutes / 60;
    let m = minutes % 60;
    match (h, m) {
        (0, _) => format!("{m} min"),
        (_, 0) => format!("{h} h"),
        _ => format!("{h} h {m} min"),
    }
}

/// Map any `swupdateRebootHour` (0..=23) to the middle hour of its six-hour window.
/// `swupdateRebootHour` is the middle of the window, so hour 0 falls in Overnight (3).
pub fn canonical_update_window_hour(hour: u32) -> u32 {
    match hour % 24 {
        0..=5 => 3,
        6..=11 => 9,
        12..=17 => 15,
        _ => 21,
    }
}

/// Format any `swupdateRebootHour` as its plain-language six-hour window (no raw numbers).
pub fn format_update_window(hour: u32) -> String {
    match canonical_update_window_hour(hour) {
        3 => "Overnight, around 3 AM (12 AM to 6 AM)".into(),
        9 => "Morning, around 9 AM (6 AM to 12 PM)".into(),
        15 => "Afternoon, around 3 PM (12 PM to 6 PM)".into(),
        _ => "Evening, around 9 PM (6 PM to 12 AM)".into(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SleepStatus {
    Disabled,
    Awake {
        next_sleep_ms: f64,
    },
    Asleep {
        wake_ms: f64,
        wake_local_label: String,
    },
    /// Within 15 minutes after the scheduled wake time — suppress offline alerts.
    WakeGrace {
        wake_ms: f64,
        since_wake_min: u32,
    },
}

/// Compute the dish's scheduled sleep status at `now_ms` using the system local offset.
pub fn sleep_status(cfg: &DishConfigState, now_ms: f64) -> SleepStatus {
    let offset = utc_offset_minutes_at(now_ms.floor() as i64);
    sleep_status_with_offset(cfg, now_ms, offset)
}

/// Compute the dish's scheduled sleep status at `now_ms` with an explicit UTC offset (minutes).
pub fn sleep_status_with_offset(
    cfg: &DishConfigState,
    now_ms: f64,
    offset_min: i32,
) -> SleepStatus {
    if !cfg.power_save_mode || !(1..=1440).contains(&cfg.power_save_duration_minutes) {
        return SleepStatus::Disabled;
    }
    let start = cfg.power_save_start_minutes % 1440;
    let dur = cfg.power_save_duration_minutes;
    let now_i64 = now_ms.floor() as i64;
    let minute_floor_ms = now_i64.div_euclid(60_000) * 60_000;
    let now_utc_min = now_i64.div_euclid(60_000).rem_euclid(1440) as u32;
    let elapsed = (now_utc_min as i32 - start as i32).rem_euclid(1440) as u32;

    if dur == 1440 || elapsed < dur {
        let remaining_min = dur.saturating_sub(elapsed);
        let wake_ms = (minute_floor_ms + i64::from(remaining_min) * 60_000) as f64;
        let wake_utc_min = (start + dur).rem_euclid(1440);
        let wake_local_min = utc_to_local_minutes(wake_utc_min, offset_min);
        return SleepStatus::Asleep {
            wake_ms,
            wake_local_label: format_minutes_12h(wake_local_min),
        };
    }

    let since_wake_min = elapsed - dur;
    if since_wake_min < WAKE_GRACE_MINUTES {
        let wake_ms = (minute_floor_ms - i64::from(since_wake_min) * 60_000) as f64;
        SleepStatus::WakeGrace {
            wake_ms,
            since_wake_min,
        }
    } else {
        let until_sleep_min = 1440 - elapsed;
        let next_sleep_ms = (minute_floor_ms + i64::from(until_sleep_min) * 60_000) as f64;
        SleepStatus::Awake { next_sleep_ms }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedDishConfigEntry {
    pub read_ms: f64,
    pub config: DishConfigState,
}

impl SavedDishConfigEntry {
    pub fn is_stale(&self, now_ms: f64) -> bool {
        now_ms - self.read_ms > STALE_CONFIG_MS
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedDishConfigsFile {
    #[serde(default)]
    dishes: BTreeMap<String, SavedDishConfigEntry>,
}

pub fn load_dish_config(folder: &Path, dish_id: &str) -> Option<SavedDishConfigEntry> {
    static HELD: LazyLock<Mutex<FileCache<Option<SavedDishConfigsFile>>>> =
        LazyLock::new(Mutex::default);
    let path = folder.join(DISH_CONFIGS_FILE);
    let file = HELD
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&path, || {
            serde_json::from_str(&fs::read_to_string(&path).ok()?).ok()
        })?;
    file.dishes.get(dish_id).cloned()
}

pub fn save_dish_config(
    folder: &Path,
    dish_id: &str,
    config: &DishConfigState,
    read_ms: f64,
) -> Result<(), String> {
    crate::shared_json::update::<SavedDishConfigsFile, _>(
        folder,
        DISH_CONFIGS_FILE,
        DISH_CONFIGS_LOCK_FILE,
        |file| {
            file.dishes.insert(
                dish_id.to_owned(),
                SavedDishConfigEntry {
                    read_ms,
                    config: config.clone(),
                },
            );
        },
    )
    .map_err(|e| format!("Could not save dish config: {e}"))
}

/// Check whether a saved sleep schedule suppresses offline alerts for `dish_id` right now.
/// Returns `Some((status, is_stale))` if a schedule is saved, or `None` if no config is cached.
pub fn saved_sleep_status(
    folder: &Path,
    dish_id: &str,
    now_ms: f64,
) -> Option<(SleepStatus, bool)> {
    let entry = load_dish_config(folder, dish_id)?;
    Some((sleep_status(&entry.config, now_ms), entry.is_stale(now_ms)))
}

/// Return the exact scheduled wake timestamp (UTC epoch ms, minute-aligned) when a dish
/// with an active sleep schedule reported shortly before its last sleep window, is now
/// 15+ minutes past its scheduled wake time, and has not reported since waking.
/// Keying notifications to this timestamp ensures midnight UTC never causes a duplicate alert.
pub fn overdue_wake_ms(cfg: &DishConfigState, reported_ms: f64, now_ms: f64) -> Option<i64> {
    if !cfg.power_save_mode
        || !(1..=1440).contains(&cfg.power_save_duration_minutes)
        || cfg.power_save_duration_minutes == 1440
    {
        return None;
    }
    let start = cfg.power_save_start_minutes % 1440;
    let dur = cfg.power_save_duration_minutes;
    let now_i64 = now_ms.floor() as i64;
    let minute_floor_ms = now_i64.div_euclid(60_000) * 60_000;
    let now_utc_min = now_i64.div_euclid(60_000).rem_euclid(1440) as u32;
    let elapsed = (now_utc_min as i32 - start as i32).rem_euclid(1440) as u32;
    if elapsed < dur {
        return None;
    }
    let since_wake_min = elapsed - dur;
    if since_wake_min < WAKE_GRACE_MINUTES {
        return None;
    }
    let last_wake_ms = minute_floor_ms - i64::from(since_wake_min) * 60_000;
    let last_sleep_start_ms = last_wake_ms as f64 - f64::from(dur) * 60_000.0;
    if reported_ms >= last_sleep_start_ms - 3_600_000.0 && reported_ms < last_wake_ms as f64 {
        Some(last_wake_ms)
    } else {
        None
    }
}

/// True when a dish with an active sleep schedule reported shortly before its last
/// sleep window, is now 15+ minutes past its scheduled wake time, and has not reported
/// since waking. Used by the recorder to alert without polling the dish.
pub fn sleep_wake_overdue(cfg: &DishConfigState, reported_ms: f64, now_ms: f64) -> bool {
    overdue_wake_ms(cfg, reported_ms, now_ms).is_some()
}

pub const PENDING_REBOOTS_FILE: &str = "pending-reboots.json";
/// After a user-started reboot, suppress offline alerts for up to 10 minutes.
pub const REBOOT_GRACE_MS: f64 = 10.0 * 60_000.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingReboot {
    pub started_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_uptime_s: Option<f64>,
    #[serde(default)]
    pub saw_silence: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PendingRebootsFile {
    #[serde(default)]
    dishes: BTreeMap<String, PendingReboot>,
}

fn load_pending_reboots_file(folder: &Path) -> PendingRebootsFile {
    static HELD: LazyLock<Mutex<FileCache<PendingRebootsFile>>> = LazyLock::new(Mutex::default);
    let path = folder.join(PENDING_REBOOTS_FILE);
    HELD.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&path, || {
            fs::read_to_string(&path)
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default()
        })
}

pub fn record_reboot_started(
    folder: &Path,
    dish_id: &str,
    started_ms: f64,
    baseline_uptime_s: Option<f64>,
) -> Result<(), String> {
    crate::shared_json::update::<PendingRebootsFile, _>(
        folder,
        PENDING_REBOOTS_FILE,
        PENDING_REBOOTS_LOCK_FILE,
        |file| {
            file.dishes.insert(
                dish_id.to_owned(),
                PendingReboot {
                    started_ms,
                    baseline_uptime_s,
                    saw_silence: false,
                },
            );
        },
    )
    .map_err(|e| format!("Could not save reboot state: {e}"))
}

pub fn load_pending_reboot(folder: &Path, dish_id: &str) -> Option<PendingReboot> {
    load_pending_reboots_file(folder)
        .dishes
        .get(dish_id)
        .cloned()
}

/// Returns the pending reboot entry if it is still inside the 10-minute grace window.
pub fn reboot_in_grace(folder: &Path, dish_id: &str, now_ms: f64) -> Option<PendingReboot> {
    let entry = load_pending_reboot(folder, dish_id)?;
    let elapsed = now_ms - entry.started_ms;
    (0.0..REBOOT_GRACE_MS).contains(&elapsed).then_some(entry)
}

/// Records that the dish stopped answering while a user-started reboot was pending.
/// Once silence has been observed, the next real reply clears the reboot grace period.
pub fn mark_reboot_saw_silence(folder: &Path, dish_id: &str, now_ms: f64) {
    let Some(cached) = load_pending_reboot(folder, dish_id) else {
        return;
    };
    let elapsed = now_ms - cached.started_ms;
    if !(0.0..REBOOT_GRACE_MS).contains(&elapsed) || cached.saw_silence {
        return;
    }
    let _ = crate::shared_json::update::<PendingRebootsFile, _>(
        folder,
        PENDING_REBOOTS_FILE,
        PENDING_REBOOTS_LOCK_FILE,
        |file| {
            if let Some(entry) = file.dishes.get_mut(dish_id) {
                let elapsed = now_ms - entry.started_ms;
                if (0.0..REBOOT_GRACE_MS).contains(&elapsed) && !entry.saw_silence {
                    entry.saw_silence = true;
                }
            }
        },
    );
}

pub fn clear_reboot(folder: &Path, dish_id: &str) {
    if load_pending_reboot(folder, dish_id).is_none() {
        return;
    }
    let _ = crate::shared_json::update::<PendingRebootsFile, _>(
        folder,
        PENDING_REBOOTS_FILE,
        PENDING_REBOOTS_LOCK_FILE,
        |file| {
            file.dishes.remove(dish_id);
        },
    );
}

/// Clears a pending reboot ONLY when a new reading shows a lower uptime, or when the dish
/// went silent during the reboot and has now answered again. Otherwise keeps the grace period
/// active for the full 10 minutes.
pub fn check_reboot_returned(
    folder: &Path,
    dish_id: &str,
    uptime_s: Option<f64>,
    now_ms: f64,
) -> bool {
    let Some(entry) = load_pending_reboot(folder, dish_id) else {
        return false;
    };
    let uptime_dropped = match (entry.baseline_uptime_s, uptime_s) {
        (Some(before), Some(now)) => now + 5.0 < before,
        _ => false,
    };
    if uptime_dropped || entry.saw_silence {
        clear_reboot(folder, dish_id);
        return true;
    }
    if now_ms - entry.started_ms >= REBOOT_GRACE_MS {
        clear_reboot(folder, dish_id);
    }
    false
}
