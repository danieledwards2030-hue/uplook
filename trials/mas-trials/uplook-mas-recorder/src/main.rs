//! Trial A: sandboxed background recorder launched by SMAppService.agent.
//! Contacts NO dish, NO router, and NO Starlink server.
//! Touches ONLY <App Group>/trial/ and Keychain service "net.etherealpulse.uplook.trial".

use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(target_os = "macos")]
const APP_GROUP: &str = "group.net.etherealpulse.uplook.shared";
#[cfg(target_os = "macos")]
const KEYCHAIN_SERVICE: &str = "net.etherealpulse.uplook.trial";
#[cfg(target_os = "macos")]
const KEYCHAIN_ACCOUNT: &str = "trial-secret";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct Heartbeat {
    pid: u32,
    started_ms: u64,
    last_ms: u64,
    count: u64,
    keychain_value: Option<String>,
    keychain_error: Option<String>,
    lock_busy_seen: bool,
    notify_sent: bool,
    notify_error: Option<String>,
    exited_cleanly: bool,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(target_os = "macos")]
fn trial_dir() -> Option<PathBuf> {
    use objc2_foundation::{NSFileManager, NSString};
    let fm = NSFileManager::defaultManager();
    let gid = NSString::from_str(APP_GROUP);
    let url = fm.containerURLForSecurityApplicationGroupIdentifier(&gid)?;
    let path = url.path()?;
    Some(PathBuf::from(path.to_string()).join("trial"))
}

#[cfg(not(target_os = "macos"))]
fn trial_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".uplook-mas-trial"))
}

fn write_atomic(path: &Path, text: &str) {
    let tmp = path.with_extension("tmp");
    if let Ok(mut f) = File::create(&tmp)
        && f.write_all(text.as_bytes()).is_ok()
        && f.sync_all().is_ok()
    {
        let _ = fs::rename(&tmp, path);
    }
}

#[cfg(target_os = "macos")]
fn read_trial_keychain() -> (Option<String>, Option<String>) {
    match keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT) {
        Ok(entry) => match entry.get_password() {
            Ok(val) => (Some(val), None),
            Err(e) => (None, Some(e.to_string())),
        },
        Err(e) => (None, Some(e.to_string())),
    }
}

#[cfg(not(target_os = "macos"))]
fn read_trial_keychain() -> (Option<String>, Option<String>) {
    (None, Some("macOS only".into()))
}

#[cfg(target_os = "macos")]
fn post_trial_notification() -> Result<(), String> {
    use objc2_foundation::NSString;
    use objc2_user_notifications::{
        UNMutableNotificationContent, UNNotificationRequest, UNNotificationSound,
        UNUserNotificationCenter,
    };

    let center = UNUserNotificationCenter::currentNotificationCenter();
    let content = UNMutableNotificationContent::new();
    let title = NSString::from_str("Uplook Trial Recorder");
    let body = NSString::from_str("Background recorder notification works inside the sandbox.");
    content.setTitle(&title);
    content.setBody(&body);
    let sound = UNNotificationSound::defaultSound();
    content.setSound(Some(&sound));
    let id = NSString::from_str(&format!("uplook-trial-{}", now_ms()));
    let req = UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
    center.addNotificationRequest_withCompletionHandler(&req, None);
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn post_trial_notification() -> Result<(), String> {
    Err("macOS only".into())
}

fn check_shared_lock_busy(dir: &Path) -> bool {
    let lock_path = dir.join("trial-router-write.lock");
    let Ok(file) = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
    else {
        return false;
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(_) => true,
    }
}

fn main() {
    let Some(dir) = trial_dir() else {
        eprintln!("Could not resolve trial directory");
        std::process::exit(2);
    };
    if fs::create_dir_all(&dir).is_err() {
        std::process::exit(2);
    }

    // Single-instance lock: a second copy exits cleanly (code 0).
    let single_lock_path = dir.join("recorder.lock");
    let Ok(single_lock) = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&single_lock_path)
    else {
        std::process::exit(2);
    };
    if single_lock.try_lock().is_err() {
        std::process::exit(0);
    }

    let hb_path = dir.join("heartbeat.json");
    let stop_flag = dir.join("stop-flag");
    let notify_flag = dir.join("notify-request");
    let keychain_flag = dir.join("keychain-request");

    let mut hb = Heartbeat {
        pid: std::process::id(),
        started_ms: now_ms(),
        last_ms: now_ms(),
        count: 0,
        ..Default::default()
    };

    loop {
        if stop_flag.exists() {
            let _ = fs::remove_file(&stop_flag);
            hb.exited_cleanly = true;
            hb.last_ms = now_ms();
            if let Ok(json) = serde_json::to_string_pretty(&hb) {
                write_atomic(&hb_path, &json);
            }
            // Exit 0 so KeepAlive { SuccessfulExit: false } does NOT respawn us.
            std::process::exit(0);
        }

        if keychain_flag.exists() {
            let _ = fs::remove_file(&keychain_flag);
            let (val, err) = read_trial_keychain();
            hb.keychain_value = val;
            hb.keychain_error = err;
        }

        if notify_flag.exists() {
            let _ = fs::remove_file(&notify_flag);
            match post_trial_notification() {
                Ok(()) => {
                    hb.notify_sent = true;
                    hb.notify_error = None;
                }
                Err(e) => {
                    hb.notify_sent = false;
                    hb.notify_error = Some(e);
                }
            }
        }

        if check_shared_lock_busy(&dir) {
            hb.lock_busy_seen = true;
        }

        hb.count += 1;
        hb.last_ms = now_ms();
        if let Ok(json) = serde_json::to_string_pretty(&hb) {
            write_atomic(&hb_path, &json);
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}
