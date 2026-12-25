//! Shared non-secret notification preferences, wording lookup, OS delivery,
//! and cross-process deduplication backed by `history.db`.

use crate::store::Store;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::sync::LazyLock;
use uplook_core::alert_engine::NOTIFICATION_THROTTLE_MS;

const PREFS_FILE: &str = "alerts-prefs.json";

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

pub fn translate_alert<'a>(key: &str, vars: impl Iterator<Item = (&'a str, &'a str)>) -> String {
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
pub fn send_os_notification(title: String, body: String) {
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

/// Atomically claim a cross-process throttle slot in `history.db` (if given), then
/// send an OS notification. Returns whether the notification was sent.
pub fn send_deduped(
    store: Option<&Store>,
    key: &str,
    title: String,
    body: String,
    now_ms: f64,
) -> bool {
    if let Some(store) = store
        && !store
            .claim_notification(key, now_ms, NOTIFICATION_THROTTLE_MS)
            .unwrap_or(false)
    {
        return false;
    }
    send_os_notification(title, body);
    true
}
