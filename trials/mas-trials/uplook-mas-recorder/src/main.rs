//! Trial A: sandboxed background recorder wrapped as `UplookRecorder.app`
//! inside `Contents/Library/LoginItems/` and launched by `SMAppService.agent`.
//! Contacts NO dish, NO router, and NO Starlink server.
//! Touches ONLY `<App Group>/trial/` and the shared Data Protection Keychain item.

#[path = "../../shared.rs"]
mod shared;

use shared::{
    GapRecord, Heartbeat, NotifyResult, TrialEvent, TrialEvents, boot_id, now_ms,
    probe_host_addresses, read_json, request_and_post_notification, trial_dir, write_json,
};
use std::fs::{self, File};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

fn push_event(list: &mut Vec<TrialEvent>, ev: TrialEvent) {
    list.push(ev);
    if list.len() > 50 {
        let drop_n = list.len() - 50;
        list.drain(0..drop_n);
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

    let events_path = dir.join("events.json");
    let pid = std::process::id();
    let cur_boot = boot_id();

    // Single-instance lock: a second copy logs a duplicate attempt and exits cleanly (code 0).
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
        let mut events: TrialEvents = read_json(&events_path).unwrap_or_default();
        push_event(
            &mut events.duplicates,
            TrialEvent {
                kind: "duplicate_exit".into(),
                pid,
                at_ms: now_ms(),
                detail: "Second copy exited cleanly because lock was already held.".into(),
            },
        );
        write_json(&events_path, &events);
        std::process::exit(0);
    }

    let hb_path = dir.join("heartbeat.json");
    let stop_flag = dir.join("stop-flag");
    let crash_flag = dir.join("crash-request");
    let notify_flag = dir.join("notify-request");
    let keychain_flag = dir.join("keychain-request");

    let start_ms = now_ms();
    let prev_hb: Option<Heartbeat> = read_json(&hb_path);

    let mut events: TrialEvents = read_json(&events_path).unwrap_or_default();
    push_event(
        &mut events.starts,
        TrialEvent {
            kind: "start".into(),
            pid,
            at_ms: start_ms,
            detail: format!("boot={cur_boot}"),
        },
    );
    if let Some(prev) = &prev_hb
        && start_ms.saturating_sub(prev.last_ms) > 15_000
    {
        let gap_s = start_ms.saturating_sub(prev.last_ms) / 1000;
        let app_was_closed = events.last_app_open_ms < prev.last_ms
            || start_ms.saturating_sub(events.last_app_open_ms) > 15_000;
        events.gaps.push(GapRecord {
            from_ms: prev.last_ms,
            to_ms: start_ms,
            gap_s,
            pid,
            app_was_closed,
        });
        if events.gaps.len() > 50 {
            let drop_n = events.gaps.len() - 50;
            events.gaps.drain(0..drop_n);
        }
        if gap_s > events.max_gap_s {
            events.max_gap_s = gap_s;
        }
    }
    write_json(&events_path, &events);

    let pending_notify: Arc<Mutex<Option<NotifyResult>>> = Arc::new(Mutex::new(None));

    let mut hb = Heartbeat {
        pid,
        started_ms: start_ms,
        last_ms: start_ms,
        count: 0,
        boot_id: cur_boot,
        host_addrs: probe_host_addresses(),
        last_crash_request_pid: prev_hb.and_then(|p| p.last_crash_request_pid),
        ..Default::default()
    };
    let mut prev_tick_ms = start_ms;

    loop {
        let now = now_ms();

        // Reload events so we see the main app's latest `last_app_open_ms` and duplicate logs.
        let mut events: TrialEvents = read_json(&events_path).unwrap_or_default();
        let mut events_dirty = false;

        if now.saturating_sub(prev_tick_ms) > 15_000 {
            let gap_s = now.saturating_sub(prev_tick_ms) / 1000;
            let app_was_closed = now.saturating_sub(events.last_app_open_ms) > 10_000;
            events.gaps.push(GapRecord {
                from_ms: prev_tick_ms,
                to_ms: now,
                gap_s,
                pid,
                app_was_closed,
            });
            if events.gaps.len() > 50 {
                let drop_n = events.gaps.len() - 50;
                events.gaps.drain(0..drop_n);
            }
            if gap_s > events.max_gap_s {
                events.max_gap_s = gap_s;
            }
            events_dirty = true;
        }
        if events.last_app_open_ms > 0 && now.saturating_sub(events.last_app_open_ms) > 12_000 {
            if !events.recorded_while_app_closed {
                events.recorded_while_app_closed = true;
                events_dirty = true;
            }
        }
        if events_dirty {
            write_json(&events_path, &events);
        }
        prev_tick_ms = now;

        if stop_flag.exists() {
            let _ = fs::remove_file(&stop_flag);
            hb.exited_cleanly = true;
            hb.last_ms = now_ms();
            write_json(&hb_path, &hb);
            // Exit 0 so KeepAlive { SuccessfulExit: false } does NOT respawn us.
            std::process::exit(0);
        }

        if crash_flag.exists() {
            let _ = fs::remove_file(&crash_flag);
            hb.last_crash_request_pid = Some(pid);
            hb.exited_cleanly = false;
            hb.last_ms = now_ms();
            write_json(&hb_path, &hb);
            // Real abnormal abort so launchd KeepAlive { SuccessfulExit: false } restarts us.
            std::process::abort();
        }

        if keychain_flag.exists() {
            let _ = fs::remove_file(&keychain_flag);
            match shared::keychain_get() {
                Ok(val) => {
                    hb.keychain_value = Some(val);
                    hb.keychain_error = None;
                }
                Err(e) => {
                    hb.keychain_value = None;
                    hb.keychain_error = Some(e);
                }
            }
        }

        if notify_flag.exists() {
            let _ = fs::remove_file(&notify_flag);
            let slot = Arc::clone(&pending_notify);
            request_and_post_notification(
                "Uplook Recorder Trial",
                "Background notification from UplookRecorder.app inside the sandbox.",
                move |res| {
                    if let Ok(mut g) = slot.lock() {
                        *g = Some(res);
                    }
                },
            );
        }

        if let Ok(mut g) = pending_notify.lock()
            && let Some(res) = g.take()
        {
            hb.notify_result = Some(res);
        }

        if check_shared_lock_busy(&dir) {
            hb.lock_busy_seen = true;
        }

        // Refresh masked host addresses periodically (every ~30 ticks / ~60s).
        if hb.count.is_multiple_of(30) {
            hb.host_addrs = probe_host_addresses();
        }

        hb.count += 1;
        hb.last_ms = now_ms();
        write_json(&hb_path, &hb);
        std::thread::sleep(Duration::from_secs(2));
    }
}
