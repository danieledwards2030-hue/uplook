//! Telling the user, once, whichever of the app and the recorder notices first.
//! `history.db` holds what was told. Also the preference, the wording and the delivery.

use crate::store::Store;
use serde_json::Value;
use std::path::PathBuf;
#[cfg(all(unix, not(all(target_os = "macos", feature = "app-store"))))]
use std::process::Command;
use std::sync::LazyLock;
use uplook_core::alert_definitions::AlertSource;
use uplook_core::alert_engine::{AlertTransition, TransitionKind, describe_transition};
use uplook_core::telemetry::{OutageEvent, canonical_cause};

const PREFS_FILE: &str = "alerts-prefs.json";
#[cfg(all(target_os = "macos", feature = "app-store"))]
const NOTIFY_STATUS_FILE: &str = "notify-status.json";
#[cfg(all(target_os = "macos", feature = "app-store"))]
const NOTIFY_AUTH_REQUEST_FILE: &str = "notify-auth-request";

#[cfg(all(target_os = "macos", feature = "app-store"))]
static IS_RECORDER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_is_recorder_process(yes: bool) {
    #[cfg(all(target_os = "macos", feature = "app-store"))]
    IS_RECORDER.store(yes, std::sync::atomic::Ordering::SeqCst);
    #[cfg(not(all(target_os = "macos", feature = "app-store")))]
    let _ = yes;
}

/// Persisted notification permission status reported by `UplookRecorder.app`.
#[derive(Debug, Clone, Default)]
pub struct NotifyAuthStatus {
    pub status: String,
    pub error: Option<String>,
    pub checked_ms: f64,
}

pub fn load_auth_status(folder: &std::path::Path) -> Option<NotifyAuthStatus> {
    #[cfg(all(target_os = "macos", feature = "app-store"))]
    {
        let text = std::fs::read_to_string(folder.join(NOTIFY_STATUS_FILE)).ok()?;
        let v: Value = serde_json::from_str(&text).ok()?;
        Some(NotifyAuthStatus {
            status: v["status"].as_str().unwrap_or("Unknown").to_owned(),
            error: v["error"].as_str().map(str::to_owned),
            checked_ms: v["checkedMs"].as_f64().unwrap_or(0.0),
        })
    }
    #[cfg(not(all(target_os = "macos", feature = "app-store")))]
    {
        let _ = folder;
        None
    }
}

pub fn request_auth_via_recorder(folder: &std::path::Path) {
    #[cfg(all(target_os = "macos", feature = "app-store"))]
    {
        let _ = std::fs::write(folder.join(NOTIFY_AUTH_REQUEST_FILE), "");
    }
    #[cfg(not(all(target_os = "macos", feature = "app-store")))]
    {
        let _ = folder;
    }
}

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

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuietHours {
    pub enabled: bool,
    pub start_minute: u16,
    pub end_minute: u16,
    #[serde(default = "default_true")]
    pub allow_critical: bool,
}

fn default_true() -> bool {
    true
}

impl Default for QuietHours {
    fn default() -> Self {
        Self {
            enabled: false,
            start_minute: 23 * 60,
            end_minute: 7 * 60,
            allow_critical: true,
        }
    }
}

const PREFS_LOCK: &str = "alerts-prefs.lock";

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct AlertsPrefsFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    system_notifications: Option<bool>,
    #[serde(default)]
    quiet_hours: QuietHours,
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

fn load_prefs_file() -> AlertsPrefsFile {
    let Ok(folder) = crate::folder() else {
        return AlertsPrefsFile::default();
    };
    crate::shared_json::load(&folder, PREFS_FILE)
}

pub fn load_pref() -> Option<bool> {
    load_prefs_file().system_notifications
}

pub fn save_pref(enabled: bool) {
    let Ok(folder) = crate::folder() else {
        return;
    };
    let _ = crate::shared_json::update(
        &folder,
        PREFS_FILE,
        PREFS_LOCK,
        |file: &mut AlertsPrefsFile| {
            file.system_notifications = Some(enabled);
        },
    );
    if enabled {
        request_auth_via_recorder(&folder);
    }
}

pub fn load_quiet_hours() -> QuietHours {
    load_prefs_file().quiet_hours
}

pub fn save_quiet_hours(qh: &QuietHours) -> Result<(), String> {
    let folder = crate::folder()?;
    crate::shared_json::update(
        &folder,
        PREFS_FILE,
        PREFS_LOCK,
        |file: &mut AlertsPrefsFile| {
            file.quiet_hours = qh.clone();
        },
    )
}

/// True when `now_ms` (in local time) falls inside `qh`. Overnight windows (`start > end`) are supported.
pub fn in_quiet_hours(qh: &QuietHours, now_ms: f64) -> bool {
    if !qh.enabled || qh.start_minute == qh.end_minute {
        return false;
    }
    use chrono::Timelike;
    let Some(utc) = chrono::DateTime::from_timestamp_millis(now_ms.round() as i64) else {
        return false;
    };
    let local = utc.with_timezone(&chrono::Local);
    let minute = (local.hour() * 60 + local.minute()) as u16;
    if qh.start_minute < qh.end_minute {
        minute >= qh.start_minute && minute < qh.end_minute
    } else {
        minute >= qh.start_minute || minute < qh.end_minute
    }
}

#[cfg(all(target_os = "macos", feature = "app-store"))]
#[link(name = "UserNotifications", kind = "framework")]
unsafe extern "C" {}

#[cfg(all(target_os = "macos", feature = "app-store"))]
fn auth_status_label(status: isize) -> &'static str {
    match status {
        0 => "Not determined",
        1 => "Denied",
        2 => "Authorized",
        3 => "Provisional",
        4 => "Ephemeral",
        _ => "Unknown",
    }
}

#[cfg(all(target_os = "macos", feature = "app-store"))]
fn save_auth_status(folder: &std::path::Path, status: &str, error: Option<String>) {
    let payload = serde_json::json!({
        "status": status,
        "error": error,
        "checkedMs": crate::now_ms(),
    });
    let _ = uplook_cloud::write_private_json(folder, NOTIFY_STATUS_FILE, &payload);
}

#[cfg(all(target_os = "macos", feature = "app-store"))]
const STATUS_REFRESH_MS: f64 = 30_000.0;

/// Called by the recorder on its wake loop to process any user-initiated permission request
/// (only asks macOS when the user explicitly turned notifications on) and regularly refresh
/// the persisted permission status so changes in System Settings are reflected.
#[cfg(all(target_os = "macos", feature = "app-store"))]
pub fn process_pending_auth_request(folder: &std::path::Path) {
    use block2::RcBlock;
    use objc2::msg_send;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2_foundation::NSError;
    use std::ptr::NonNull;

    let req_path = folder.join(NOTIFY_AUTH_REQUEST_FILE);
    let ask_user = req_path.exists();
    if ask_user {
        let _ = std::fs::remove_file(&req_path);
    } else if let Some(prev) = load_auth_status(folder) {
        let age = crate::now_ms() - prev.checked_ms;
        if (0.0..STATUS_REFRESH_MS).contains(&age) {
            return;
        }
    }

    autoreleasepool(|_| {
        let Some(center_cls) = AnyClass::get(c"UNUserNotificationCenter") else {
            save_auth_status(
                folder,
                "Unavailable",
                Some("UserNotifications framework unavailable.".into()),
            );
            return;
        };

        let folder_for_cb = folder.to_path_buf();
        unsafe {
            let center: Retained<AnyObject> = msg_send![center_cls, currentNotificationCenter];
            if ask_user {
                let opts: usize = (1 << 1) | (1 << 2); // Sound | Alert
                let auth_block = RcBlock::new(move |_granted: Bool, err: *mut NSError| {
                    let auth_err = if err.is_null() {
                        None
                    } else {
                        Some((*err).localizedDescription().to_string())
                    };
                    let folder_inner = folder_for_cb.clone();
                    let center2: Retained<AnyObject> =
                        msg_send![center_cls, currentNotificationCenter];
                    let settings_block = RcBlock::new(move |settings: NonNull<AnyObject>| {
                        let raw: isize = msg_send![settings.as_ref(), authorizationStatus];
                        save_auth_status(&folder_inner, auth_status_label(raw), auth_err.clone());
                    });
                    let (): () = msg_send![
                        &center2,
                        getNotificationSettingsWithCompletionHandler: &*settings_block
                    ];
                });
                let (): () = msg_send![
                    &center,
                    requestAuthorizationWithOptions: opts,
                    completionHandler: &*auth_block
                ];
            } else {
                let settings_block = RcBlock::new(move |settings: NonNull<AnyObject>| {
                    let raw: isize = msg_send![settings.as_ref(), authorizationStatus];
                    save_auth_status(&folder_for_cb, auth_status_label(raw), None);
                });
                let (): () = msg_send![
                    &center,
                    getNotificationSettingsWithCompletionHandler: &*settings_block
                ];
            }
        }
    });
}

#[cfg(not(all(target_os = "macos", feature = "app-store")))]
pub fn process_pending_auth_request(_folder: &std::path::Path) {}

#[cfg(all(target_os = "macos", feature = "app-store"))]
pub fn detect_support() -> (bool, Option<String>) {
    let Ok(folder) = crate::folder() else {
        return (false, Some("Shared app folder is unavailable.".into()));
    };
    if crate::autostart::is_off(&folder) {
        return (
            true,
            Some("Notifications need background recording to be turned on.".into()),
        );
    }
    match load_auth_status(&folder) {
        Some(s) if s.status == "Denied" => (
            true,
            Some("Notifications are turned off for Uplook Recorder in System Settings.".into()),
        ),
        Some(s) => (true, s.error),
        None => (true, None),
    }
}

#[cfg(all(target_os = "macos", not(feature = "app-store")))]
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

/// Windows shows a notification only from an app it knows by an id like this.
#[cfg(windows)]
const APP_ID: &str = "net.etherealpulse.uplook";

#[cfg(windows)]
fn toast_notifier() -> windows::core::Result<windows::UI::Notifications::ToastNotifier> {
    use windows::UI::Notifications::ToastNotificationManager;
    static KNOWN: std::sync::Once = std::sync::Once::new();
    KNOWN.call_once(|| {
        let key = format!(r"Software\Classes\AppUserModelId\{APP_ID}");
        let _ = crate::windows_registry::set(&key, "DisplayName", "Uplook");
    });
    ToastNotificationManager::CreateToastNotifierWithId(&APP_ID.into())
}

#[cfg(windows)]
fn show_toast(title: &str, body: &str) -> windows::core::Result<()> {
    use windows::UI::Notifications::{
        ToastNotification, ToastNotificationManager, ToastTemplateType,
    };
    let page = ToastNotificationManager::GetTemplateContent(ToastTemplateType::ToastText02)?;
    // Set as text, so a device's name cannot add markup.
    let lines = page.GetElementsByTagName(&"text".into())?;
    for (at, text) in [title, body].into_iter().enumerate() {
        let text = page.CreateTextNode(&text.into())?;
        lines.Item(at as u32)?.AppendChild(&text)?;
    }
    toast_notifier()?.Show(&ToastNotification::CreateToastNotification(&page)?)
}

#[cfg(windows)]
pub fn detect_support() -> (bool, Option<String>) {
    use windows::UI::Notifications::NotificationSetting;
    // Windows may not know the setting until the first notification.
    let setting = toast_notifier().and_then(|notifier| notifier.Setting());
    if setting.is_ok_and(|setting| setting != NotificationSetting::Enabled) {
        return (
            false,
            Some(
                "Notifications are turned off for Uplook in Windows Settings (System → Notifications)."
                    .into(),
            ),
        );
    }
    (true, None)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub fn detect_support() -> (bool, Option<String>) {
    (
        false,
        Some("System notifications are not supported on this operating system yet.".into()),
    )
}

#[cfg(target_os = "linux")]
fn sanitize_notify_title(input: &str) -> String {
    input.chars().filter(|ch| !ch.is_control()).collect()
}

#[cfg(target_os = "linux")]
fn sanitize_notify_body(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_control() {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Send an OS notification on a background thread so callers never block.
/// In Mac App Store builds, ONLY the background recorder sends system notifications.
fn send_os_notification(title: String, body: String) {
    #[cfg(all(target_os = "macos", feature = "app-store"))]
    {
        if !IS_RECORDER.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        use block2::RcBlock;
        use objc2::msg_send;
        use objc2::rc::{Retained, autoreleasepool};
        use objc2::runtime::{AnyClass, AnyObject};
        use objc2_foundation::{NSError, NSString};

        autoreleasepool(|_| {
            let (Some(center_cls), Some(content_cls), Some(sound_cls), Some(req_cls)) = (
                AnyClass::get(c"UNUserNotificationCenter"),
                AnyClass::get(c"UNMutableNotificationContent"),
                AnyClass::get(c"UNNotificationSound"),
                AnyClass::get(c"UNNotificationRequest"),
            ) else {
                return;
            };
            unsafe {
                let content: Retained<AnyObject> = msg_send![content_cls, new];
                let ns_title = NSString::from_str(&title);
                let ns_body = NSString::from_str(&body);
                let (): () = msg_send![&content, setTitle: &*ns_title];
                let (): () = msg_send![&content, setBody: &*ns_body];
                let sound: Retained<AnyObject> = msg_send![sound_cls, defaultSound];
                let (): () = msg_send![&content, setSound: &*sound];
                static NOTIFY_SEQ: std::sync::atomic::AtomicU64 =
                    std::sync::atomic::AtomicU64::new(0);
                let seq = NOTIFY_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let id = NSString::from_str(&format!("uplook-{}-{seq}", crate::now_ms() as u64));
                let nil_trigger: *const AnyObject = std::ptr::null();
                let req: Retained<AnyObject> = msg_send![
                    req_cls,
                    requestWithIdentifier: &*id,
                    content: &*content,
                    trigger: nil_trigger
                ];
                let folder = crate::folder().ok();
                let block = RcBlock::new(move |del_err: *mut NSError| {
                    if !del_err.is_null()
                        && let Some(f) = &folder
                    {
                        let msg = (*del_err).localizedDescription().to_string();
                        let status = load_auth_status(f)
                            .map(|s| s.status)
                            .unwrap_or_else(|| "Unknown".into());
                        save_auth_status(f, &status, Some(msg));
                    }
                });
                let center: Retained<AnyObject> = msg_send![center_cls, currentNotificationCenter];
                let (): () = msg_send![
                    &center,
                    addNotificationRequest: &*req,
                    withCompletionHandler: &*block
                ];
            }
        });
    }
    #[cfg(not(all(target_os = "macos", feature = "app-store")))]
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        {
            let _ = Command::new("/usr/bin/osascript")
                .args([
                    "-e",
                    "on run {t, b}",
                    "-e",
                    "display notification b with title t",
                    "-e",
                    "end run",
                    "--",
                    &title,
                    &body,
                ])
                .status();
        }
        #[cfg(target_os = "linux")]
        {
            let safe_title = sanitize_notify_title(&title);
            let safe_body = sanitize_notify_body(&body);
            // After "--", a device named like an option is still only text.
            let _ = Command::new("notify-send")
                .args(["--", &safe_title, &safe_body])
                .status();
        }
        #[cfg(windows)]
        {
            let _ = show_toast(&title, &body);
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        {
            let _ = (title, body);
        }
    });
}

fn wanted() -> bool {
    load_pref() == Some(true) && detect_support().0
}

fn should_send_os(is_critical: bool, now_ms: f64) -> bool {
    if !wanted() {
        return false;
    }
    let qh = load_quiet_hours();
    if in_quiet_hours(&qh, now_ms) {
        return is_critical && qh.allow_critical;
    }
    true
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

fn is_non_recorder_app_store() -> bool {
    #[cfg(all(target_os = "macos", feature = "app-store"))]
    {
        !IS_RECORDER.load(std::sync::atomic::Ordering::SeqCst)
    }
    #[cfg(not(all(target_os = "macos", feature = "app-store")))]
    {
        false
    }
}

/// Tells of an outage that is still news. When not `live` it is only noted as told.
/// Never notifies for scheduled sleep (`OUTAGE_SLEEPING`).
pub fn outage(store: &Store, dish: &str, event: &OutageEvent, live: bool, now_ms: f64) {
    if is_non_recorder_app_store() || !outage_is_news(event, now_ms) {
        return;
    }
    let prefix = format!("outage-{dish}:");
    let cause = canonical_cause(&event.cause);
    let key = format!("{prefix}{}:{cause}", event.start_ms as i64);
    // Noted whatever the preference, so that turning it on brings no old news.
    if store.claim_notice(&key, now_ms).unwrap_or(false) && live && should_send_os(true, now_ms) {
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
    if is_non_recorder_app_store() {
        return false;
    }
    let wake_key = format!("sleep-wake-overdue-{dish}-{wake_ms}");
    let unreach_key = alert_prefix(dish, AlertSource::System) + "dishUnreachable";
    let pending_key = format!("sleep-wake-pending-{dish}");
    if store.claim_notice(&wake_key, now_ms).unwrap_or(false)
        && store.claim_notice(&unreach_key, now_ms).unwrap_or(false)
    {
        let _ = store.claim_notice(&pending_key, now_ms);
        if should_send_os(true, now_ms) {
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
    if is_non_recorder_app_store() {
        return false;
    }
    let pending_key = format!("sleep-wake-pending-{dish}");
    if !store.release_notice(&pending_key).unwrap_or(false) {
        return false;
    }
    let unreach_key = alert_prefix(dish, AlertSource::System) + "dishUnreachable";
    let _ = store.release_notice(&unreach_key);
    if should_send_os(true, crate::now_ms()) {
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
    if is_non_recorder_app_store() {
        return;
    }
    let Some(notice) = describe_transition(transition, &|key, vars| {
        translate_alert(key, vars.iter().map(|(k, v)| (k.as_str(), v.as_str())))
    }) else {
        return;
    };
    let spec = &transition.spec.spec;
    let is_critical = spec.severity == uplook_core::telemetry::Severity::Critical;
    let key = alert_prefix(dish, transition.source) + &spec.key;
    let first = match transition.kind {
        TransitionKind::Fired => store.claim_notice(&key, now_ms),
        TransitionKind::Cleared => store.release_notice(&key),
    };
    if first.unwrap_or(false) && live && should_send_os(is_critical, now_ms) {
        send_os_notification(notice.title, notice.body);
    }
}

/// Forgets alerts that ended unseen, so that they are told when they come back.
pub fn settle(store: &Store, dish: &str, source: AlertSource, active: &[&str]) {
    if is_non_recorder_app_store() {
        return;
    }
    let prefix = alert_prefix(dish, source);
    for key in store.notices(&prefix).unwrap_or_default() {
        if !active.contains(&key.as_str()) {
            let _ = store.release_notice(&(prefix.clone() + &key));
        }
    }
}

/// Sends a one-shot rule notification when notifications are enabled.
pub fn rule_notice(title: &str, body: &str) {
    if is_non_recorder_app_store() {
        return;
    }
    if should_send_os(false, crate::now_ms()) {
        send_os_notification(title.to_owned(), body.to_owned());
    }
}

/// Sends a one-shot device join/leave notification when notifications are enabled.
pub fn device_notice(title: &str, body: &str) {
    if should_send_os(false, crate::now_ms()) {
        send_os_notification(title.to_owned(), body.to_owned());
    }
}
