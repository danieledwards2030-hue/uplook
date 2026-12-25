use crate::store::Store;
use crate::{autostart, notify, now_ms, usage};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::path::Path;
use std::time::{Duration, SystemTime};
use uplook_cloud::{Account, CloudError, DeviceKind, Read, Session, Vault, main_router, vault};
use uplook_core::alert_definitions::AlertFlags;
use uplook_core::alert_engine::{AlertEngine, AlertObservation, DishReading, describe_transition};
use uplook_core::router_presence::router_presence;
use uplook_core::telemetry::{
    EventKind, OutageEvent, RouterReadings, TelemetryAccumulator, canonical_cause,
    decode_history_window, decode_outage_events, outage_event_kind,
};
use uplook_core::{energy_buckets, latency_buckets};

/// The dish holds fifteen minutes, so this loses nothing and leaves room for two
/// failures. Do not shorten it.
const READ_EVERY_MS: f64 = 5.0 * 60_000.0;
const RETRY_AFTER_MS: f64 = 60_000.0;
/// Usually final, but one stray refusal must not end the recording for good.
const SIGNED_OUT_RETRY_MS: f64 = 30.0 * 60_000.0;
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

/// Points the app at a stand-in for Starlink on this machine.
const STAND_IN_PORT: &str = "UPLOOK_ACCOUNT_PORT";

pub fn account(session: Session, vault: Option<Vault>) -> Account {
    let account = match std::env::var(STAND_IN_PORT).map(|port| port.parse()) {
        Ok(Ok(port)) => Account::against_local(session, port),
        _ => Account::new(session),
    };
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
    Other(String),
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SignedOut => CloudError::SignedOut.fmt(f),
            Self::Other(what) => f.write_str(what),
        }
    }
}

impl From<CloudError> for Problem {
    fn from(error: CloudError) -> Self {
        match error {
            CloudError::SignedOut => Self::SignedOut,
            // A device's refusal can quote its id.
            CloudError::Device(_) => Self::Other("Your dish did not answer".into()),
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
    seen_outages: HashSet<(i64, String)>,
}

fn claim(folder: &Path) -> Option<File> {
    let lock = File::create(folder.join("recorder.lock")).ok()?;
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

fn built_at(app: &Path) -> Option<SystemTime> {
    fs::metadata(app).ok()?.modified().ok()
}

/// Records until told to stop. Returns the exit code.
pub fn run() -> Result<u8, String> {
    let folder = crate::folder()?;
    // Two would only ask twice.
    let Some(_claim) = claim_patiently(&folder) else {
        return Ok(0);
    };
    let app = std::env::current_exe().map_err(|error| error.to_string())?;
    let started_as = built_at(&app);
    let mut store = Store::open(&folder).map_err(|error| error.to_string())?;
    let mut recorder = None;
    let mut held = HashMap::new();
    let mut next_ms = Report::read(&store)
        .last_read_ms
        .map_or(0.0, |last| last + READ_EVERY_MS);
    loop {
        if autostart::is_off(&folder) || !vault::holds_login(&folder) {
            return Ok(0);
        }
        let built = built_at(&app);
        let settled = built
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age > LOOK_EVERY);
        if built != started_as && settled {
            return Ok(RESTART);
        }
        let now = now_ms();
        // A clock set back must not stop recording.
        if now >= next_ms || next_ms - now > READ_EVERY_MS {
            let account = match &mut recorder {
                Some(account) => account,
                None => {
                    // Refused or not there: asking again would nag. The app will.
                    let opened = Vault::open(&folder).and_then(|vault| {
                        let session = vault.load().ok_or("the saved login could not be read")?;
                        Ok((session, vault))
                    });
                    match opened {
                        Ok((session, vault)) => recorder.insert(account(session, Some(vault))),
                        Err(error) => {
                            let _ = store.note(PROBLEM, &error);
                            return Ok(0);
                        }
                    }
                }
            };
            let outcome = read(account, &mut store, &mut held);
            let problem = outcome
                .as_ref()
                .err()
                .map_or(String::new(), Problem::to_string);
            let _ = store.note(PROBLEM, &problem);
            if outcome.is_ok() {
                let _ = store.note(LAST_READ, &now.to_string());
            }
            next_ms = now
                + match outcome {
                    Ok(()) => READ_EVERY_MS,
                    Err(Problem::SignedOut) => SIGNED_OUT_RETRY_MS,
                    Err(Problem::Other(_)) => RETRY_AFTER_MS,
                };
        }
        std::thread::sleep(LOOK_EVERY);
    }
}

fn read(
    account: &mut Account,
    store: &mut Store,
    held: &mut HashMap<String, Kit>,
) -> Result<(), Problem> {
    let now = now_ms();
    let mut dishes = account.devices()?;
    dishes.retain(|device| {
        device.kind == DeviceKind::Dish && now - device.reported_ms < REPORTED_WITHIN_MS
    });
    let mut outcome = Err(Problem::Other(
        "No dish on your account has reported in the last hour".into(),
    ));
    for dish in &dishes {
        let read = read_dish(account, store, held, &dish.id);
        // One dish answering is recording. Another's trouble must not hide it.
        if read.is_ok() || outcome.is_err() {
            outcome = read;
        }
    }
    outcome
}

fn read_dish(
    account: &mut Account,
    store: &mut Store,
    held: &mut HashMap<String, Kit>,
    dish: &str,
) -> Result<(), Problem> {
    let history = account.read(dish, Read::DishHistory)?;
    let now = now_ms();
    if !held.contains_key(dish) {
        // What was kept before a restart, so that a minute cut in two is still whole.
        let mut before = TelemetryAccumulator::new(HELD_MS);
        before.seed(&store.samples(dish, now - HELD_MS)?);
        let stored_events = store.events(dish).unwrap_or_default();
        let outages_baseline_taken = !stored_events.is_empty();
        let seen_outages = stored_events
            .iter()
            .filter(|e| outage_event_kind(&e.cause) == EventKind::Outage)
            .map(outage_key)
            .collect();
        let kit = Kit {
            samples: before,
            router: None,
            alerts: AlertEngine::default(),
            dish_baseline_taken: false,
            outages_baseline_taken,
            seen_outages,
        };
        held.insert(dish.to_owned(), kit);
    }
    let kit = held.get_mut(dish).expect("it was just put there");
    let fresh = kit.samples.ingest(
        decode_history_window(&history, now),
        RouterReadings::default(),
    );
    let events = decode_outage_events(&history).unwrap_or_default();
    notify_new_outages(store, dish, kit, &events, now);
    // Every minute that gained a sample, counted whole.
    let from = fresh.first().map_or(f64::MAX, |first| {
        (first.timestamp_ms / 60_000.0).floor() * 60_000.0
    });
    let all = kit.samples.samples();
    let touched = &all[all.partition_point(|sample| sample.timestamp_ms < from)..];
    let energy = energy_buckets::fold_samples_to_minutes(touched);
    let latency = latency_buckets::fold_samples_to_minutes(touched);
    store.record(dish, &fresh, &energy, &latency, &events)?;

    let newest = store.newest_sky_ms(dish)?;
    if newest.is_none_or(|taken| now - taken >= SKY_EVERY_MS)
        && let Ok(map) = account.read(dish, Read::ObstructionMap)
    {
        store.add_sky(dish, &map)?;
    }
    // The dish is recorded by now, whatever its router says.
    count_devices(account, store, kit, dish);
    Ok(())
}

/// One light read of the router, at the same pace as the dish. Its counters hold
/// everything since a device connected, so nothing needs asking more often.
fn count_devices(account: &mut Account, store: &Store, kit: &mut Kit, dish: &str) {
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
        notify_dish_status(store, dish, kit, &status, now);
    }
    // Left unknown after a failure, so that the dish is asked again.
    let Some(router) = router else { return };
    let Ok(reply) = account.read(&router.0, Read::RouterClients) else {
        return;
    };
    kit.router = Some(router);
    if let Some(clients) = reply["clients"].as_array()
        && let Err(error) = usage::count(store, dish, clients, now_ms())
    {
        let _ = store.note("device totals problem", &error);
    }
}

fn outage_key(event: &OutageEvent) -> (i64, String) {
    (
        event.start_ms as i64,
        canonical_cause(&event.cause).to_owned(),
    )
}

fn notify_new_outages(
    store: &Store,
    dish: &str,
    kit: &mut Kit,
    events: &[OutageEvent],
    now_ms: f64,
) {
    let outages: Vec<_> = events
        .iter()
        .filter(|e| outage_event_kind(&e.cause) == EventKind::Outage)
        .collect();
    if !kit.outages_baseline_taken {
        for event in outages {
            kit.seen_outages.insert(outage_key(event));
        }
        kit.outages_baseline_taken = true;
        return;
    }
    let wants_notify = notify::load_pref() == Some(true) && notify::detect_support().0;
    for event in outages {
        let key = outage_key(event);
        if !kit.seen_outages.insert(key.clone()) {
            continue;
        }
        if !wants_notify {
            continue;
        }
        let cause_label = notify::text(&format!("events.{}.label", key.1))
            .map(str::to_owned)
            .unwrap_or_else(|| key.1.replace('_', " ").to_lowercase());
        let dur_s = (event.duration_ms / 1000.0).max(0.0).round() as u64;
        let body = if dur_s > 0 {
            format!("{cause_label} ({dur_s}s)")
        } else {
            cause_label
        };
        let dedup_key = format!("outage-{dish}:{}:{}", key.0, key.1);
        notify::send_deduped(
            Some(store),
            &dedup_key,
            "Starlink outage".into(),
            body,
            now_ms,
        );
    }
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
    let transitions = kit.alerts.update(&obs);
    if !kit.dish_baseline_taken {
        kit.dish_baseline_taken = true;
        return;
    }
    if notify::load_pref() != Some(true) || !notify::detect_support().0 {
        return;
    }
    for transition in &transitions {
        if let Some(notif) = describe_transition(transition, &|key, vars| {
            notify::translate_alert(key, vars.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        }) {
            let dedup_key = format!("dish-{dish}:{}", notif.key);
            notify::send_deduped(Some(store), &dedup_key, notif.title, notif.body, now_ms);
        }
    }
}
