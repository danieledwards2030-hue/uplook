use crate::store::Store;
use crate::{autostart, dish_settings, notify, now_ms, rules, usage};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, File};
use std::path::Path;
use std::time::{Duration, SystemTime};
use uplook_cloud::{Account, CloudError, DeviceKind, Read, Session, Vault, main_router, vault};
use uplook_core::alert_definitions::{AlertFlags, AlertSource, DISH_UNREACHABLE};
use uplook_core::alert_engine::{AlertEngine, AlertObservation, DishReading, SystemReading};
use uplook_core::router_presence::router_presence;
use uplook_core::telemetry::{
    EventKind, OutageEvent, RouterReadings, TelemetryAccumulator, decode_history_window,
    decode_outage_events, outage_event_kind,
};
use uplook_core::{energy_buckets, latency_buckets};

/// The dish holds fifteen minutes, so this loses nothing and leaves room for two
/// failures. Do not shorten it.
const READ_EVERY_MS: f64 = 5.0 * 60_000.0;
const RETRY_AFTER_MS: f64 = 60_000.0;
/// Usually final, but one stray refusal must not end the recording for good.
const SIGNED_OUT_RETRY_MS: f64 = 30.0 * 60_000.0;
/// More than the clock is ever nudged by.
const CLOCK_SET_BACK_MS: f64 = 60_000.0;
const SKY_EVERY_MS: f64 = 3_600_000.0;
/// Which router is a dish's own hardly ever changes.
const ROUTER_KNOWN_MS: f64 = 3_600_000.0;
/// A dish that has been quiet for longer is not asked.
const REPORTED_WITHIN_MS: f64 = 3_600_000.0;
const HELD_MS: f64 = 30.0 * 60_000.0;
/// Short, and measured against the clock, so that waking from sleep is noticed.
const LOOK_EVERY: Duration = Duration::from_secs(15);

/// Tells the system to start the recorder again.
const RESTART: u8 = 3;
const LAST_READ: &str = "last read";
const PROBLEM: &str = "problem";
/// One read can fail by chance.
const SILENT_AFTER: u32 = 3;

/// Points the app at a stand-in for Starlink on this machine.
#[cfg(not(feature = "app-store"))]
const STAND_IN_PORT: &str = "UPLOOK_ACCOUNT_PORT";

pub fn account(session: Session, vault: Option<Vault>) -> Account {
    #[cfg(not(feature = "app-store"))]
    let account = match std::env::var(STAND_IN_PORT).map(|port| port.parse()) {
        Ok(Ok(port)) => Account::against_local(session, port),
        _ => Account::new(session),
    };
    #[cfg(feature = "app-store")]
    let account = Account::new(session);
    account.sharing(vault)
}

/// How the recorder is doing, as it last wrote it down.
#[derive(Clone, Default)]
pub struct Report {
    pub last_read_ms: Option<f64>,
    pub problem: Option<String>,
}

impl Report {
    pub fn read(store: &Store) -> Self {
        let noted = |name| store.noted(name).ok().flatten();
        Self {
            last_read_ms: noted(LAST_READ).and_then(|text| text.parse().ok()),
            problem: noted(PROBLEM).filter(|text| !text.is_empty()),
        }
    }
}

enum Problem {
    SignedOut,
    /// A dish was asked and did not answer, or has long been quiet. Asking it sooner than
    /// usual would be another poll.
    Quiet(&'static str),
    Other(String),
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SignedOut => CloudError::SignedOut.fmt(f),
            Self::Quiet(what) => f.write_str(what),
            Self::Other(what) => f.write_str(what),
        }
    }
}

impl From<CloudError> for Problem {
    fn from(error: CloudError) -> Self {
        match error {
            CloudError::SignedOut => Self::SignedOut,
            // A device's refusal can quote its id.
            CloudError::Device(_) => Self::Quiet("Your dish did not answer"),
            other => Self::Other(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for Problem {
    fn from(error: rusqlite::Error) -> Self {
        Self::Other(format!("History could not be saved: {error}"))
    }
}

/// What is held in memory of one dish.
struct Kit {
    samples: TelemetryAccumulator,
    /// Its main router, and when the dish named it.
    router: Option<(String, f64)>,
    alerts: AlertEngine,
    dish_baseline_taken: bool,
    outages_baseline_taken: bool,
    /// Reads in a row that the dish did not answer.
    unanswered: u32,
}

fn claim(folder: &Path) -> Option<File> {
    let mut options = File::options();
    options.write(true).create(true).truncate(false);
    let lock = options.open(folder.join("recorder.lock")).ok()?;
    lock.try_lock().ok().map(|()| lock)
}

/// The app holds the claim for an instant whenever it looks whether this runs.
fn claim_patiently(folder: &Path) -> Option<File> {
    (0..5).find_map(|_| {
        claim(folder).or_else(|| {
            std::thread::sleep(Duration::from_millis(400));
            None
        })
    })
}

pub fn is_running(folder: &Path) -> bool {
    claim(folder).is_none()
}

/// Acquires `recorder.lock` exclusively with a brief retry so a momentary status probe
/// from Settings does not fail a restore, keeping the file open until dropped.
pub fn try_lock_recorder(folder: &Path) -> Result<File, String> {
    fs::create_dir_all(folder).map_err(|e| format!("Could not open Uplook folder: {e}"))?;
    let mut options = File::options();
    options.write(true).create(true).truncate(false);
    let lock = options
        .open(folder.join("recorder.lock"))
        .map_err(|e| format!("Could not check whether background recording is running: {e}"))?;
    for attempt in 0..10 {
        if lock.try_lock().is_ok() {
            return Ok(lock);
        }
        if attempt < 9 {
            std::thread::sleep(Duration::from_millis(150));
        }
    }
    Err("Turn off background recording before restoring a backup.".into())
}

fn built_at(app: &Path) -> Option<SystemTime> {
    fs::metadata(app).ok()?.modified().ok()
}

fn stop_flag_targets_other(folder: &Path, app: &Path) -> bool {
    let flag = autostart::stop_flag_path(folder);
    #[cfg(windows)]
    {
        match fs::read_to_string(&flag) {
            Ok(target) => {
                let target = target.trim();
                target.is_empty() || !target.eq_ignore_ascii_case(&app.to_string_lossy())
            }
            Err(_) => false,
        }
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        flag.exists()
    }
}

/// Records until told to stop. Returns the exit code.
pub fn run() -> Result<u8, String> {
    let folder = crate::folder()?;
    if !crate::migrate::is_setup_complete(&folder) {
        return Ok(0);
    }
    // Two would only ask twice. On Windows, a replacement spawned during a folder upgrade
    // waits up to 60s while stop-flag tells the previous recorder to exit.
    let _claim = {
        #[cfg(windows)]
        {
            let flag = autostart::stop_flag_path(&folder);
            let mut got = claim_patiently(&folder);
            if got.is_none() && flag.exists() {
                let current = std::env::current_exe().unwrap_or_default();
                let mut post_flag_retries: u8 = 0;
                for _ in 0..60 {
                    std::thread::sleep(Duration::from_secs(1));
                    if let Some(lock) = claim(&folder) {
                        if !stop_flag_targets_other(&folder, &current) {
                            let _ = fs::remove_file(&flag);
                        }
                        got = Some(lock);
                        break;
                    }
                    if !flag.exists() {
                        post_flag_retries = post_flag_retries.saturating_add(1);
                        if post_flag_retries >= 5 {
                            break;
                        }
                    }
                }
            }
            let Some(lock) = got else {
                return Ok(0);
            };
            lock
        }
        #[cfg(not(windows))]
        {
            let Some(lock) = claim_patiently(&folder) else {
                return Ok(0);
            };
            lock
        }
    };
    notify::set_is_recorder_process(true);
    let mut store = Store::open(&folder).map_err(|error| error.to_string())?;
    let mut held = HashMap::new();
    let app = std::env::current_exe().map_err(|error| error.to_string())?;
    let started_as = built_at(&app);
    let mut recorder = None;
    let mut next_ms = Report::read(&store)
        .last_read_ms
        .map_or(0.0, |last| last.min(now_ms()) + READ_EVERY_MS);
    // The login Starlink last refused. Nothing is asked with it until the next try.
    let mut refused: Option<Session> = None;
    let mut last_tick_ms = now_ms();
    let mut missing_exe_checks: u8 = 0;
    loop {
        if stop_flag_targets_other(&folder, &app) {
            break;
        }
        if !crate::migrate::is_setup_complete(&folder) || autostart::is_off_by_files(&folder) {
            return Ok(0);
        }
        notify::process_pending_auth_request(&folder);
        let built = built_at(&app);
        if started_as.is_some() && built.is_none() {
            missing_exe_checks = missing_exe_checks.saturating_add(1);
            if missing_exe_checks >= 2 {
                return Ok(0);
            }
        } else {
            missing_exe_checks = 0;
        }
        let settled = built
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age > LOOK_EVERY);
        if built != started_as && settled {
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::process::CommandExt;
                drop(store);
                drop(_claim);
                let args: Vec<_> = std::env::args_os().skip(1).collect();
                let _ = std::process::Command::new(&app).args(args).exec();
            }
            return Ok(RESTART);
        }
        if !vault::holds_login(&folder) {
            recorder = None;
            refused = None;
            let _ = store.note(PROBLEM, "Waiting for you to sign in");
            next_ms = 0.0;
            last_tick_ms = now_ms();
            std::thread::sleep(LOOK_EVERY);
            continue;
        }
        let now = now_ms();
        let sleep_jumped = now - last_tick_ms > (LOOK_EVERY.as_millis() as f64) * 3.0;
        // A clock set back must not stop recording.
        if now < last_tick_ms - CLOCK_SET_BACK_MS {
            next_ms = now;
        }
        last_tick_ms = now;
        if refused.is_some() && signed_in_again(&folder, refused.as_ref()) {
            refused = None;
            recorder = None;
            next_ms = now;
        }
        if now >= next_ms {
            let account = match &mut recorder {
                Some(account) => account,
                None => {
                    // Stay idle (no requests) until a readable login is available.
                    let opened = Vault::open(&folder).and_then(|vault| {
                        let session = vault.load()?.ok_or("Waiting for you to sign in")?;
                        Ok((session, vault))
                    });
                    match opened {
                        Ok((session, vault)) => recorder.insert(account(session, Some(vault))),
                        Err(error) => {
                            let _ = store.note(PROBLEM, &error);
                            next_ms = now + RETRY_AFTER_MS;
                            std::thread::sleep(LOOK_EVERY);
                            continue;
                        }
                    }
                }
            };
            let outcome = read(account, &mut store, &folder, &mut held);
            let problem = outcome
                .as_ref()
                .err()
                .map_or(String::new(), Problem::to_string);
            let _ = store.note(PROBLEM, &problem);
            if outcome.is_ok() {
                let _ = store.note(LAST_READ, &now.to_string());
            }
            // From memory, because the saved login can be out of reach just now.
            refused = matches!(outcome, Err(Problem::SignedOut)).then(|| account.session().clone());
            next_ms = now
                + match outcome {
                    Ok(()) | Err(Problem::Quiet(_)) => READ_EVERY_MS,
                    Err(Problem::SignedOut) => SIGNED_OUT_RETRY_MS,
                    Err(Problem::Other(_)) => RETRY_AFTER_MS,
                };
        } else if refused.is_none() && (sleep_jumped || rules::any_rule_due(&folder, now)) {
            let account = match &mut recorder {
                Some(account) => Some(account),
                None => {
                    let opened = Vault::open(&folder).and_then(|vault| {
                        let session = vault.load()?.ok_or("Waiting for you to sign in")?;
                        Ok((session, vault))
                    });
                    match opened {
                        Ok((session, vault)) => {
                            Some(recorder.insert(account(session, Some(vault))))
                        }
                        Err(_) => None,
                    }
                }
            };
            if let Some(account) = account {
                // Items 7 & 8: start/end schedules and countdowns within ~1 minute (and
                // immediately after sleep), using only the approved read/write/read-back.
                rules::tick_all_dishes(account, &store, &folder, now, sleep_jumped);
            }
        }
        std::thread::sleep(LOOK_EVERY);
    }
    drop(store);
    drop(_claim);
    if stop_flag_targets_other(&folder, &app) {
        let _ = fs::remove_file(autostart::stop_flag_path(&folder));
    }
    Ok(0)
}

fn saved_login(folder: &Path) -> Option<Session> {
    Vault::open(folder).ok()?.load().ok()?
}

fn signed_in_again(folder: &Path, refused: Option<&Session>) -> bool {
    let kept = saved_login(folder);
    kept.is_some() && kept.as_ref() != refused
}

fn read(
    account: &mut Account,
    store: &mut Store,
    folder: &Path,
    held: &mut HashMap<String, Kit>,
) -> Result<(), Problem> {
    let now = now_ms();
    let mut dishes = account.devices()?;
    for device in dishes.iter().filter(|d| d.kind == DeviceKind::Dish) {
        rules::note_dish_reported(folder, &device.id, device.reported_ms);
        if let Some(entry) = dish_settings::load_dish_config(folder, &device.id)
            && let Some(wake_ms) =
                dish_settings::overdue_wake_ms(&entry.config, device.reported_ms, now)
        {
            notify::sleep_wake_overdue(store, &device.id, wake_ms, entry.is_stale(now), now);
        }
    }
    dishes.retain(|device| {
        device.kind == DeviceKind::Dish && now - device.reported_ms < REPORTED_WITHIN_MS
    });
    let mut outcome = Err(Problem::Quiet(
        "No dish on your account has reported in the last hour",
    ));
    for dish in &dishes {
        let read = read_dish(account, store, folder, held, &dish.id);
        // One dish answering is recording. Another's trouble must not hide it.
        if read.is_ok() || outcome.is_err() {
            outcome = read;
        }
    }
    check_sky_reminders(folder, now);
    tell_unreadable_rules(folder, store);
    outcome
}

/// Once, until they can be read again.
fn tell_unreadable_rules(folder: &Path, store: &Store) {
    const TOLD: &str = "rules unreadable";
    let told = store
        .noted(TOLD)
        .ok()
        .flatten()
        .is_some_and(|t| !t.is_empty());
    match rules::read_rules(folder) {
        Err(_) if !told => {
            let _ = store.note(TOLD, "1");
            notify::rule_notice(
                "Network rules have stopped",
                "Your saved rules could not be read. Open Network in Uplook to see what to do.",
            );
        }
        Ok(_) if told => {
            let _ = store.note(TOLD, "");
        }
        _ => {}
    }
}

fn check_sky_reminders(folder: &Path, now_ms: f64) {
    let body = match crate::setup_state::take_due_reminders(folder, now_ms) {
        0 => return,
        1 => "Open Setup helper → Check the sky to review your updated obstruction map.",
        _ => "Open Setup helper → Check the sky to review your dishes' updated obstruction maps.",
    };
    notify::device_notice("Time to check your sky map", body);
}

fn read_dish(
    account: &mut Account,
    store: &mut Store,
    folder: &Path,
    held: &mut HashMap<String, Kit>,
    dish: &str,
) -> Result<(), Problem> {
    let history = account.read(dish, Read::DishHistory);
    let rec_now = now_ms();
    // One that has not answered since the recorder started may be switched off for good,
    // unless a user-started reboot is pending (in which case track silence and alert after 10 min).
    if let Err(CloudError::Device(_)) = &history {
        if let Some(kit) = held.get_mut(dish) {
            notify_answered(store, folder, dish, kit, false);
        } else if dish_settings::load_pending_reboot(folder, dish).is_some() {
            if dish_settings::reboot_in_grace(folder, dish, rec_now).is_some() {
                dish_settings::mark_reboot_saw_silence(folder, dish, rec_now);
            } else {
                let system = SystemReading {
                    alerts: AlertFlags::from_iter([(DISH_UNREACHABLE.to_owned(), true)]),
                    at_ms: rec_now,
                };
                let obs = AlertObservation {
                    system: Some(system),
                    ..AlertObservation::default()
                };
                let mut tracker = AlertEngine::default();
                for transition in &tracker.update(&obs) {
                    notify::alert(store, dish, transition, true, rec_now);
                }
                dish_settings::clear_reboot(folder, dish);
            }
        }
    }
    let history = history?;
    let now = now_ms();
    if !held.contains_key(dish) {
        // What was kept before a restart, so that a minute cut in two is still whole.
        let mut before = TelemetryAccumulator::new(HELD_MS);
        before.seed(&store.samples(dish, now - HELD_MS)?);
        let outages_baseline_taken = store.events(dish).is_ok_and(|kept| !kept.is_empty());
        let kit = Kit {
            samples: before,
            router: None,
            alerts: AlertEngine::default(),
            dish_baseline_taken: false,
            outages_baseline_taken,
            unanswered: 0,
        };
        held.insert(dish.to_owned(), kit);
    }
    let kit = held.get_mut(dish).expect("it was just put there");
    let mut next_samples = kit.samples.clone();
    let fresh = next_samples.ingest(
        decode_history_window(&history, now),
        RouterReadings::default(),
    );
    let events = decode_outage_events(&history).unwrap_or_default();
    // Every minute that gained a sample, counted whole.
    let from = fresh.first().map_or(f64::MAX, |first| {
        (first.timestamp_ms / 60_000.0).floor() * 60_000.0
    });
    let all = next_samples.samples();
    let touched = &all[all.partition_point(|sample| sample.timestamp_ms < from)..];
    let energy = energy_buckets::fold_samples_to_minutes(touched);
    let latency = latency_buckets::fold_samples_to_minutes(touched);
    store.record(dish, &fresh, &energy, &latency, &events)?;
    kit.samples = next_samples;
    notify_answered(store, folder, dish, kit, true);
    notify_outages(store, dish, kit, &events, now);

    if let Err(error) = store.summarize_old_minutes(dish, now) {
        let _ = store.note("history upkeep problem", &error.to_string());
    }
    if let Err(error) = store.compact_old_months(dish, now) {
        let _ = store.note("history upkeep problem", &error.to_string());
    }

    let newest = store.newest_sky_ms(dish)?;
    if newest.is_none_or(|taken| now - taken >= SKY_EVERY_MS)
        && let Ok(map) = account.read(dish, Read::ObstructionMap)
    {
        store.add_sky(dish, &map)?;
    }
    // The dish is recorded by now, whatever its router says.
    count_devices(account, store, folder, kit, dish);
    Ok(())
}

/// One light read of the router, at the same pace as the dish. Its counters hold
/// everything since a device connected, so nothing needs asking more often.
fn count_devices(account: &mut Account, store: &Store, folder: &Path, kit: &mut Kit, dish: &str) {
    let now = now_ms();
    let known = kit.router.take();
    let mut fetched_status = None;
    let router = known
        .filter(|(_, named_ms)| now - named_ms < ROUTER_KNOWN_MS)
        .or_else(|| {
            let status = account.read(dish, Read::DishStatus).ok()?;
            let id = main_router(&status).ok();
            fetched_status = Some(status);
            Some((id?, now))
        });
    if let Some(status) = fetched_status {
        if let Some(uptime_s) = uplook_cloud::number(&status["deviceState"]["uptimeS"]) {
            dish_settings::check_reboot_returned(folder, dish, Some(uptime_s), now);
        }
        notify_dish_status(store, dish, kit, &status, now);
        let _ = store.note_aim(dish, &status, now);
        if let Some(version) = status["deviceInfo"]["softwareVersion"].as_str() {
            let _ = store.note_firmware(dish, "dish", version, now);
        }
    }
    // Left unknown after a failure, so that the dish is asked again.
    let Some(router) = router else { return };
    let Ok(reply) = account.read(&router.0, Read::RouterClients) else {
        return;
    };
    let router_id = router.0.clone();
    kit.router = Some(router);
    if let Some(clients) = reply["clients"].as_array() {
        let now = now_ms();
        if let Err(error) = usage::count(store, dish, clients, now) {
            let _ = store.note("device totals problem", &error);
        }
        crate::device_notify::process_client_read(folder, store, dish, clients, now);
        // Data limits stay on the 5-minute read (item 7). Fresh host detection happens right before every pause (item 1).
        rules::evaluate_and_apply_dish(
            account,
            Some(store),
            folder,
            dish,
            &router_id,
            Some(clients),
            now,
            None,
            false,
        );
    }
}

fn notify_outages(store: &Store, dish: &str, kit: &mut Kit, events: &[OutageEvent], now_ms: f64) {
    for event in events {
        if outage_event_kind(&event.cause) == EventKind::Outage {
            notify::outage(store, dish, event, kit.outages_baseline_taken, now_ms);
        }
    }
    kit.outages_baseline_taken = true;
}

fn notify_dish_status(store: &Store, dish: &str, kit: &mut Kit, status: &Value, now_ms: f64) {
    let mut flags = AlertFlags::new();
    if let Some(map) = status["alerts"].as_object() {
        for (k, v) in map {
            flags.insert(k.clone(), v == true);
        }
    }
    let obs = AlertObservation {
        dish: Some(DishReading {
            alerts: Some(flags),
            at_ms: now_ms,
            eth_speed_mbps: uplook_cloud::number(&status["ethSpeedMbps"]),
            router_presence: Some(router_presence(status, now_ms)),
        }),
        ..AlertObservation::default()
    };
    for transition in &kit.alerts.update(&obs) {
        notify::alert(store, dish, transition, kit.dish_baseline_taken, now_ms);
    }
    kit.dish_baseline_taken = true;
    let active = kit.alerts.active_alerts();
    let active: Vec<_> = active
        .iter()
        .filter(|alert| alert.source == AlertSource::Dish)
        .map(|alert| alert.spec.key.as_ref())
        .collect();
    notify::settle(store, dish, AlertSource::Dish, &active);
}

/// Counts reads the dish left unanswered in a row, and tells when it has gone or is back.
/// Suppresses offline alerts while the dish is scheduled asleep or within 15 minutes of waking.
fn notify_answered(store: &Store, folder: &Path, dish: &str, kit: &mut Kit, answered: bool) {
    kit.unanswered = if answered { 0 } else { kit.unanswered + 1 };
    let now = now_ms();
    if !answered {
        if dish_settings::reboot_in_grace(folder, dish, now).is_some() {
            dish_settings::mark_reboot_saw_silence(folder, dish, now);
            return;
        }
        if matches!(
            dish_settings::saved_sleep_status(folder, dish, now),
            Some((
                dish_settings::SleepStatus::Asleep { .. }
                    | dish_settings::SleepStatus::WakeGrace { .. },
                _
            ))
        ) {
            return;
        }
    }
    if answered {
        dish_settings::check_reboot_returned(folder, dish, None, now);
        notify::dish_back_after_sleep(store, dish);
    }
    let silent = kit.unanswered >= SILENT_AFTER;
    let system = SystemReading {
        alerts: AlertFlags::from_iter([(DISH_UNREACHABLE.to_owned(), silent)]),
        at_ms: now,
    };
    let obs = AlertObservation {
        system: Some(system),
        ..AlertObservation::default()
    };
    for transition in &kit.alerts.update(&obs) {
        notify::alert(store, dish, transition, true, now);
    }
    if answered {
        notify::settle(store, dish, AlertSource::System, &[]);
    }
}
