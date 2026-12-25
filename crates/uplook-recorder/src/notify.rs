//! Telling the user, once, whichever of the app and the recorder notices first.
//! `history.db` holds what was told. Also the preference, the wording and the delivery.

use crate::store::Store;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::sync::LazyLock;
use uplook_core::alert_definitions::AlertSource;
use uplook_core::alert_engine::{AlertTransition, TransitionKind, describe_transition};
use uplook_core::telemetry::{OutageEvent, canonical_cause};

const PREFS_FILE: &str = "alerts-prefs.json";
/// Shorter outages are only listed.
const WORTH_TELLING_MS: f64 = 10_000.0;
/// Older news is only listed, such as after the computer was off.
const STILL_NEWS_MS: f64 = 30.0 * 60_000.0;
const KEEP_OUTAGES_MS: f64 = 24.0 * 3_600_000.0;

fn replace_brand(value: &mut Value) {
    match value {
        Value::String(s) => {
            if s.contains("Dishylink") {
                *s = s.replace("Dishylink", "Uplook");
            }
        }
        Value::Array(items) => {
            for item in items {
                replace_brand(item);
            }
        }
        Value::Object(map) => {
            for val in map.values_mut() {
                replace_brand(val);
            }
        }
        _ => {}
    }
}

static ENGLISH: LazyLock<Value> = LazyLock::new(|| {
    let mut value: Value = serde_json::from_str(include_str!("../../../assets/locales/en.json"))
        .expect("the bundled wording is valid JSON");
    replace_brand(&mut value);
    value
});

pub fn text(key: &str) -> Option<&'static str> {
    key.split('.')
        .try_fold(&*ENGLISH, |held, part| held.get(part))?
        .as_str()
}

fn translate_alert<'a>(key: &str, vars: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let mut out = text(key).unwrap_or(key).to_owned();
    for (name, value) in vars {
        out = out.replace(&format!("{{{{{name}}}}}"), value);
    }
    out
}

pub fn prefs_path() -> Option<PathBuf> {
    crate::folder().ok().map(|f| f.join(PREFS_FILE))
}

pub fn load_pref() -> Option<bool> {
    let path = prefs_path()?;
    let content = std::fs::read_to_string(path).ok()?;
    let parsed: Value = serde_json::from_str(&content).ok()?;
    parsed["systemNotifications"].as_bool()
}

pub fn save_pref(enabled: bool) {
    let Some(path) = prefs_path() else {
        return;
    };
    let payload = json!({ "systemNotifications": enabled });
    if let Ok(text) = serde_json::to_string_pretty(&payload) {
        let _ = std::fs::write(path, text);
    }
}

#[cfg(target_os = "macos")]
pub fn detect_support() -> (bool, Option<String>) {
    if std::path::Path::new("/usr/bin/osascript").exists() {
        (true, None)
    } else {
        (
            false,
            Some("osascript was not found, so macOS notifications cannot be sent.".into()),
        )
    }
}

#[cfg(target_os = "linux")]
pub fn detect_support() -> (bool, Option<String>) {
    let found = std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| dir.join("notify-send").is_file())
    });
    if found {
        (true, None)
    } else {
        (
            false,
            Some("Install notify-send (libnotify) to receive desktop notifications.".into()),
        )
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn detect_support() -> (bool, Option<String>) {
    (
        false,
        Some("System notifications are not supported on this operating system yet.".into()),
    )
}

#[cfg(target_os = "macos")]
fn escape_applescript(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            _ => out.push(ch),
        }
    }
    out
}

/// Send an OS notification on a background thread so callers never block.
/// When `UPLOOK_NOTIFY_LOG` is set (fake-Starlink test runs only), also append a JSON line
/// so tests can count exact notifications emitted by both app and recorder on Linux CI.
fn send_os_notification(title: String, body: String) {
    if let Some(path) = std::env::var_os("UPLOOK_NOTIFY_LOG") {
        let entry = json!({ "title": title, "body": body });
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            use std::io::Write;
            let _ = writeln!(file, "{entry}");
        }
        return;
    }
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        {
            let script = format!(
                "display notification \"{}\" with title \"{}\"",
                escape_applescript(&body),
                escape_applescript(&title)
            );
            let _ = Command::new("/usr/bin/osascript")
                .args(["-e", &script])
                .status();
        }
        #[cfg(target_os = "linux")]
        {
            let _ = Command::new("notify-send").args([&title, &body]).status();
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = (title, body);
        }
    });
}

fn wanted() -> bool {
    if std::env::var_os("UPLOOK_NOTIFY_LOG").is_some() {
        return true;
    }
    load_pref() == Some(true) && detect_support().0
}

pub fn format_readable_seconds(seconds: f64) -> String {
    let whole = seconds.max(0.0).round() as u64;
    if whole == 0 {
        return String::new();
    }
    let hours = whole / 3600;
    let minutes = (whole % 3600) / 60;
    let secs = whole % 60;
    if hours > 0 && minutes > 0 {
        format!("{hours} h {minutes} min")
    } else if hours > 0 {
        format!("{hours} h")
    } else if minutes > 0 && secs > 0 {
        format!("{minutes} min {secs} s")
    } else if minutes > 0 {
        format!("{minutes} min")
    } else {
        format!("{secs} s")
    }
}

pub fn outage_is_news(event: &OutageEvent, now_ms: f64) -> bool {
    if canonical_cause(&event.cause) == "SLEEPING" {
        return false;
    }
    event.duration_ms >= WORTH_TELLING_MS
        && now_ms - (event.start_ms + event.duration_ms) <= STILL_NEWS_MS
}

pub fn describe_outage(event: &OutageEvent) -> String {
    let cause = canonical_cause(&event.cause);
    let label = text(&format!("events.{cause}.label"))
        .map_or_else(|| cause.replace('_', " ").to_lowercase(), str::to_owned);
    let len = format_readable_seconds(event.duration_ms / 1000.0);
    if len.is_empty() {
        label
    } else {
        format!("{label} ({len})")
    }
}

/// Tells of an outage that is still news. When not `live` it is only noted as told.
/// Never notifies for scheduled sleep (`OUTAGE_SLEEPING`).
pub fn outage(store: &Store, dish: &str, event: &OutageEvent, live: bool, now_ms: f64) {
    if !outage_is_news(event, now_ms) {
        return;
    }
    let prefix = format!("outage-{dish}:");
    let cause = canonical_cause(&event.cause);
    let key = format!("{prefix}{}:{cause}", event.start_ms as i64);
    // Noted whatever the preference, so that turning it on brings no old news.
    if store.claim_notice(&key, now_ms).unwrap_or(false) && live && wanted() {
        send_os_notification("Starlink outage".into(), describe_outage(event));
    }
    let _ = store.forget_notices(&prefix, now_ms - KEEP_OUTAGES_MS);
}

fn alert_prefix(dish: &str, source: AlertSource) -> String {
    format!("alert-{dish}:{}:", source.name())
}

/// Shared one-shot notification when a dish fails to return 15 minutes after a scheduled wake.
/// Claims BOTH the wake-time key (`wake_ms`, never the UTC day) and the shared
/// `system:dishUnreachable` alert key so the app and recorder send at most ONE notification total.
pub fn sleep_wake_overdue(
    store: &Store,
    dish: &str,
    wake_ms: i64,
    is_stale: bool,
    now_ms: f64,
) -> bool {
    let wake_key = format!("sleep-wake-overdue-{dish}-{wake_ms}");
    let unreach_key = alert_prefix(dish, AlertSource::System) + "dishUnreachable";
    let pending_key = format!("sleep-wake-pending-{dish}");
    let first_wake = store.claim_notice(&wake_key, now_ms).unwrap_or(false);
    let first_unreach = store.claim_notice(&unreach_key, now_ms).unwrap_or(false);
    if first_wake && first_unreach {
        let _ = store.claim_notice(&pending_key, now_ms);
        if wanted() {
            let stale_note = if is_stale {
                " (Saved sleep schedule may be out of date.)"
            } else {
                ""
            };
            send_os_notification(
                "Dish did not return after sleep".into(),
                format!(
                    "Your dish has not reported 15 minutes after its scheduled wake time.{stale_note}"
                ),
            );
            return true;
        }
    }
    false
}

/// Shared one-shot notification when a dish answers again after `"Dish did not return after sleep"`.
/// Atomically releases `sleep-wake-pending-{dish}` and `system:dishUnreachable` so app and recorder
/// send at most ONE `"Dish is back"` notification (and no duplicate `"Dish is answering"` notice).
pub fn dish_back_after_sleep(store: &Store, dish: &str) -> bool {
    let pending_key = format!("sleep-wake-pending-{dish}");
    if !store.release_notice(&pending_key).unwrap_or(false) {
        return false;
    }
    let unreach_key = alert_prefix(dish, AlertSource::System) + "dishUnreachable";
    let _ = store.release_notice(&unreach_key);
    if wanted() {
        send_os_notification(
            "Dish is back".into(),
            "Your dish is answering again after its missed wake time.".into(),
        );
        return true;
    }
    false
}

/// Tells of an alert that began or ended. When not `live` it is only noted as told.
pub fn alert(store: &Store, dish: &str, transition: &AlertTransition, live: bool, now_ms: f64) {
    let Some(notice) = describe_transition(transition, &|key, vars| {
        translate_alert(key, vars.iter().map(|(k, v)| (k.as_str(), v.as_str())))
    }) else {
        return;
    };
    let spec = &transition.spec.spec;
    let key = alert_prefix(dish, transition.source) + &spec.key;
    let first = match transition.kind {
        TransitionKind::Fired => store.claim_notice(&key, now_ms),
        TransitionKind::Cleared => store.release_notice(&key),
    };
    if first.unwrap_or(false) && live && wanted() {
        send_os_notification(notice.title, notice.body);
    }
}

/// Forgets alerts that ended unseen, so that they are told when they come back.
pub fn settle(store: &Store, dish: &str, source: AlertSource, active: &[&str]) {
    let prefix = alert_prefix(dish, source);
    for key in store.notices(&prefix).unwrap_or_default() {
        if !active.contains(&key.as_str()) {
            let _ = store.release_notice(&(prefix.clone() + &key));
        }
    }
}

/// Sends a one-shot rule notification when notifications are enabled.
pub fn rule_notice(title: &str, body: &str) {
    if wanted() {
        send_os_notification(title.to_owned(), body.to_owned());
    }
}
