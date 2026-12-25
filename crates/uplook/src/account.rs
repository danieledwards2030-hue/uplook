//! What the signed-in Starlink account says about the user's dish. Each load asks the
//! dish through Starlink, so it repeats only while the window is there to be read.

use crate::device_prefs::SavedRouterConfigs;
use crate::feed::{RETENTION_MS, Shared, now_ms};
use crate::login::Login;
use crate::network;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use uplook_cloud::{
    Account, CloudError, Device, DeviceKind, MAX_DEVICE_NAME_CHARS, Read, ServiceLine, Session,
    main_router, number, router_config_is_complete,
};
use uplook_core::client_rates::usage_key;
use uplook_core::host_identity::client_is_host;
use uplook_core::telemetry::{
    OutageEvent, TelemetryAccumulator, TelemetrySample, decode_wifi_history_events,
};
use uplook_recorder::{SkySnapshot, Store, Usage, is_device};

/// The cadence the user asked for, and the dish's own over a local network. Each asks
/// only for the history, which holds every second since the last. Do not shorten it.
const LIVE_EVERY: Duration = Duration::from_secs(5);
/// Everything that moves slower than that: the dish's status and last report.
const STATUS_EVERY: Duration = Duration::from_secs(60);
/// Plans and data use move slowest of all.
const PLAN_EVERY: Duration = Duration::from_secs(15 * 60);
/// The router is asked only while its page shows. Its speeds are averages over fifteen
/// seconds, so asking more often would tell nothing new. Do not shorten these.
const DEVICES_EVERY: Duration = Duration::from_secs(15);
const ROUTER_EVERY: Duration = Duration::from_secs(60);
const ROUTER_LOG_EVERY: Duration = Duration::from_secs(5 * 60);
/// As far back as a device's chart goes.
const SPEEDS_KEPT_MS: f64 = 15.0 * 60_000.0;
const DISH_REMEMBERS_MS: f64 = 14.0 * 60_000.0;

/// A dish that has not reported for longer than this is treated calmly as off/quiet.
pub const DISH_QUIET_AFTER_MS: f64 = 3_600_000.0;

pub fn dish_is_quiet(reported_ms: f64, now_ms: f64) -> bool {
    reported_ms <= 0.0 || now_ms - reported_ms > DISH_QUIET_AFTER_MS
}

/// The chosen dish's router, as it last answered.
#[derive(Clone, Default)]
pub struct Router {
    pub status: Value,
    /// When `Read::RouterStatus` last succeeded.
    pub status_read_ms: Option<f64>,
    pub radios: Value,
    /// Why there are no temperatures.
    pub radios_problem: Option<String>,
    /// Devices, mesh nodes and the router itself.
    pub clients: Vec<Value>,
    /// True when `clients` came from `Read::RouterStatus` because `Read::RouterClients` had no devices.
    pub clients_from_status: bool,
    /// Privacy-safe summary of `RouterClients` and `RouterStatus.clients` (counts & roles only).
    pub clients_diag: String,
    /// None until its log has been read.
    pub events: Option<Vec<OutageEvent>>,
    /// What the recorder has counted.
    pub usage: Usage,
    /// Each device's readings since the page was opened.
    pub speeds: HashMap<String, Vec<TelemetrySample>>,
    pub read_ms: Option<f64>,
    pub problem: Option<String>,
}

pub struct Overview {
    /// Someone is waiting on a load they asked for.
    pub loading: bool,
    /// Any load is under way.
    busy: bool,
    /// Timed loads that have failed in a row, which spaces the next ones out.
    failures: u32,
    /// When each dish last reported to Starlink, latest first.
    pub reported_ms: Vec<f64>,
    /// User-given Starlink nickname for each dish (matching `reported_ms`), if any.
    pub dish_names: Vec<Option<String>>,
    pub chosen: usize,
    pub dish: Option<String>,
    /// What the recorder kept of its log.
    pub past_events: Arc<Vec<OutageEvent>>,
    /// Hourly copies of its map, oldest first.
    pub skies: Arc<Vec<SkySnapshot>>,
    pub uptime_s: Option<f64>,
    pub signal_quality: Option<f64>,
    /// The chosen dish's main router id, or a plain-language reason there is none.
    pub main_router: Result<String, String>,
    pub router: Arc<Router>,
    /// The plan the chosen dish is on.
    pub plan: Option<Arc<ServiceLine>>,
    pub loaded_ms: Option<f64>,
    pub error: Option<String>,
    /// Technical error detail shown on hover only (dish id redacted).
    pub error_detail: Option<String>,
    /// Consecutive `CloudError::Device` failures (dish unreachable through Starlink relay).
    pub dish_offline_streak: u32,
    /// Consecutive `CloudError::Unreachable` failures (this computer cannot reach Starlink).
    pub internet_down_streak: u32,
    /// True after 3 consecutive `CloudError::Device` failures on a dish that reported recently.
    /// Cleared only by a real reply from the dish (never merely by becoming quiet).
    pub dish_unreachable: bool,
    /// True when the selected dish has not reported in over an hour (switched off / quiet).
    pub dish_quiet: bool,
    /// True when Starlink itself cannot be reached from this computer.
    pub internet_unreachable: bool,
    pub signed_out: bool,
    /// When the last load ended, however it went.
    finished: Option<Instant>,
}

impl Default for Overview {
    fn default() -> Self {
        Self {
            loading: false,
            busy: false,
            failures: 0,
            reported_ms: Vec::new(),
            dish_names: Vec::new(),
            chosen: 0,
            dish: None,
            past_events: Arc::default(),
            skies: Arc::default(),
            uptime_s: None,
            signal_quality: None,
            main_router: Err("Your dish has not named its router yet.".into()),
            router: Arc::default(),
            plan: None,
            loaded_ms: None,
            error: None,
            error_detail: None,
            dish_offline_streak: 0,
            internet_down_streak: 0,
            dish_unreachable: false,
            dish_quiet: false,
            internet_unreachable: false,
            signed_out: false,
            finished: None,
        }
    }
}

pub enum SpeedTestOutcome {
    Started,
    Status(Value),
    SignedOut,
    Failed(String),
}

pub struct SpeedTestReply {
    pub dish_id: String,
    pub run_id: u64,
    pub outcome: SpeedTestOutcome,
}

#[derive(Debug, Clone)]
pub enum DeviceWriteOutcome {
    Confirmed {
        message: String,
    },
    ConfirmedWithWarning {
        message: String,
    },
    NeedsConfirmMissing {
        message: String,
        missing: Vec<String>,
        client_id: u64,
        paused: Option<bool>,
        new_name: Option<String>,
        live: Value,
    },
    NoEffect {
        message: String,
    },
    Failed {
        message: String,
        detail: Option<String>,
    },
    SignedOut,
}

#[derive(Default)]
pub struct PauseSafety {
    pub protected_keys: HashSet<String>,
    pub chosen_host: Option<String>,
    pub joined: Vec<(String, String)>,
    pub allow_missing: bool,
}

enum WorkerMsg {
    Load(Load),
    StartSpeedTest {
        dish_id: String,
        router_id: String,
        run_id: u64,
        reply: Sender<SpeedTestReply>,
    },
    PollSpeedTest {
        dish_id: String,
        router_id: String,
        run_id: u64,
        reply: Sender<SpeedTestReply>,
    },
    SetDevicePaused {
        dish_id: String,
        router_id: String,
        client_id: u64,
        paused: bool,
        live: Value,
        safety: PauseSafety,
        reply: Sender<DeviceWriteOutcome>,
    },
    RenameDevice {
        dish_id: String,
        router_id: String,
        client_id: u64,
        new_name: String,
        live: Value,
        allow_missing: bool,
        reply: Sender<DeviceWriteOutcome>,
    },
}

struct Load {
    dish: usize,
    timed: bool,
    /// The router's page is showing.
    network: bool,
}

pub struct AccountFeed {
    /// The chosen dish's readings, in the form the dashboard draws.
    pub live: Shared,
    overview: Arc<Mutex<Overview>>,
    load: Sender<WorkerMsg>,
}

impl AccountFeed {
    pub fn start(login: Login, wake: impl Fn() + Send + 'static) -> Self {
        let account = uplook_recorder::account(login.session, login.vault);
        let folder = uplook_recorder::folder().ok();
        let store = folder.as_deref().and_then(|dir| Store::open(dir).ok());
        Self::spawn(account, store, folder, wake)
    }

    /// Connect strictly to a local fake Starlink on `127.0.0.1:<port>` for testing.
    pub fn start_local(port: u16, wake: impl Fn() + Send + 'static) -> Self {
        let session = Session::new(vec![("Starlink.Com.Sso".into(), "fake-local".into())]);
        let account = Account::against_local(session, port);
        // Only persist router-configs in a temp folder explicitly passed for restart tests.
        let configs_folder = std::env::var_os("UPLOOK_PREVIEW_STORE_DIR").map(PathBuf::from);
        Self::spawn(account, None, configs_folder, wake)
    }

    fn spawn(
        account: Account,
        store: Option<Store>,
        configs_folder: Option<PathBuf>,
        wake: impl Fn() + Send + 'static,
    ) -> Self {
        let (load, asked) = channel();
        let initial_router_err = "Your dish has not named its router yet.";
        let initial_overview = Overview {
            main_router: Err(initial_router_err.into()),
            ..Overview::default()
        };
        let feed = Self {
            live: Shared::default(),
            overview: Arc::new(Mutex::new(initial_overview)),
            load,
        };
        let worker = Worker {
            account,
            live: feed.live.clone(),
            overview: feed.overview.clone(),
            held: TelemetryAccumulator::new(RETENTION_MS),
            dishes: Vec::new(),
            showing: None,
            status_read: None,
            plan_read: None,
            lines: Vec::new(),
            router: Router::default(),
            main_router: Err(initial_router_err),
            devices_read: None,
            router_read: None,
            router_log_read: None,
            saved_configs: SavedRouterConfigs::load(configs_folder),
            store,
        };
        std::thread::spawn(move || worker.run(&asked, &wake));
        feed.load(0);
        feed
    }

    /// The dish on show, as Starlink names it.
    pub fn dish(&self) -> Option<String> {
        self.overview().dish.clone()
    }

    pub fn overview(&self) -> MutexGuard<'_, Overview> {
        lock(&self.overview)
    }

    /// Load a dish by its place in the list. Ignored while one is loading.
    pub fn load(&self, dish: usize) {
        let mut overview = self.overview();
        if !overview.loading {
            overview.loading = self
                .load
                .send(WorkerMsg::Load(Load {
                    dish,
                    timed: false,
                    network: false,
                }))
                .is_ok();
            overview.busy |= overview.loading;
        }
    }

    /// Ask the worker to trigger `startSpeedtest` once on the selected dish's main router.
    pub fn start_speed_test(
        &self,
        dish_id: String,
        router_id: String,
        run_id: u64,
        reply: Sender<SpeedTestReply>,
    ) {
        let _ = self.load.send(WorkerMsg::StartSpeedTest {
            dish_id,
            router_id,
            run_id,
            reply,
        });
    }

    /// Ask the worker for one `getSpeedtestStatus` poll while a user-started test is running.
    pub fn poll_speed_test(
        &self,
        dish_id: String,
        router_id: String,
        run_id: u64,
        reply: Sender<SpeedTestReply>,
    ) {
        let _ = self.load.send(WorkerMsg::PollSpeedTest {
            dish_id,
            router_id,
            run_id,
            reply,
        });
    }

    /// Pause or unpause one device on the selected dish's main router (read -> write once -> read-back).
    #[allow(clippy::too_many_arguments)]
    pub fn set_device_paused(
        &self,
        dish_id: String,
        router_id: String,
        client_id: u64,
        paused: bool,
        live: Value,
        safety: PauseSafety,
        reply: Sender<DeviceWriteOutcome>,
    ) {
        let _ = self.load.send(WorkerMsg::SetDevicePaused {
            dish_id,
            router_id,
            client_id,
            paused,
            live,
            safety,
            reply,
        });
    }

    /// Rename one device on the selected dish's main router (read -> write once -> read-back).
    #[allow(clippy::too_many_arguments)]
    pub fn rename_device(
        &self,
        dish_id: String,
        router_id: String,
        client_id: u64,
        new_name: String,
        live: Value,
        allow_missing: bool,
        reply: Sender<DeviceWriteOutcome>,
    ) {
        let _ = self.load.send(WorkerMsg::RenameDevice {
            dish_id,
            router_id,
            client_id,
            new_name,
            live,
            allow_missing,
            reply,
        });
    }

    /// Call while the window can be seen. Loads when it is time, and returns how long
    /// to wait before calling again.
    pub fn keep_live(&self, network: bool) -> Duration {
        let mut overview = self.overview();
        let Some(finished) = overview.finished.filter(|_| !overview.busy) else {
            return LIVE_EVERY;
        };
        let every = (LIVE_EVERY * 2u32.pow(overview.failures.min(4))).min(STATUS_EVERY);
        if let Some(left) = every
            .checked_sub(finished.elapsed())
            .filter(|d| !d.is_zero())
        {
            return left;
        }
        let dish = overview.chosen;
        overview.busy = self
            .load
            .send(WorkerMsg::Load(Load {
                dish,
                timed: true,
                network,
            }))
            .is_ok();
        LIVE_EVERY
    }
}

fn format_index_info(reply: &Value) -> String {
    let has_idx = reply["hasClientIndex"].as_bool();
    let idx = reply["clientIndex"].as_u64();
    match (has_idx, idx) {
        (Some(true), Some(i)) => format!("hasClientIndex=true clientIndex={i}"),
        (Some(true), None) => "hasClientIndex=true".into(),
        _ => String::new(),
    }
}

/// Counts entries by role/iface/id-presence without including any names, MACs, IPs, or IDs.
fn format_client_diag(clients: &[Value], index_info: &str) -> String {
    let mut roles: HashMap<String, usize> = HashMap::new();
    let mut with_mac = 0usize;
    let mut with_id = 0usize;
    let mut with_name = 0usize;
    for c in clients {
        let role = match &c["role"] {
            Value::Null => "(omitted)".to_owned(),
            Value::String(s) if s.is_empty() => "(empty)".to_owned(),
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        *roles.entry(role).or_insert(0) += 1;
        if c["macAddress"].as_str().is_some_and(|s| !s.is_empty()) {
            with_mac += 1;
        }
        if c["clientId"].as_u64().is_some() {
            with_id += 1;
        }
        if c["name"].as_str().is_some_and(|s| !s.is_empty())
            || c["givenName"].as_str().is_some_and(|s| !s.is_empty())
        {
            with_name += 1;
        }
    }
    let mut role_pairs: Vec<_> = roles.into_iter().collect();
    role_pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let roles_str = if role_pairs.is_empty() {
        "none".to_owned()
    } else {
        role_pairs
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut out = format!(
        "{} total [roles: {roles_str}; withMac={with_mac}, withClientId={with_id}, withName={with_name}]",
        clients.len()
    );
    if !index_info.is_empty() {
        out.push_str(&format!(" ({index_info})"));
    }
    out
}

fn config_entry_label(entry: &Value) -> String {
    entry["givenName"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| entry["name"].as_str().filter(|s| !s.is_empty()))
        .or_else(|| entry["macAddress"].as_str().filter(|s| !s.is_empty()))
        .map(str::to_owned)
        .unwrap_or_else(|| {
            entry["clientId"]
                .as_u64()
                .map_or("device".to_owned(), |id| format!("device #{id}"))
        })
}

fn entry_matches_id(a: &Value, id: Option<u64>, mac: Option<&str>) -> bool {
    if let Some(cid) = id
        && a["clientId"].as_u64() == Some(cid)
    {
        return true;
    }
    if let Some(m) = mac.filter(|s| !s.is_empty())
        && a["macAddress"]
            .as_str()
            .is_some_and(|am| am.eq_ignore_ascii_case(m))
    {
        return true;
    }
    false
}

/// Checks whether any device known to have saved settings or paused state is missing
/// from `current` (comparing against live clients and any earlier `wifiGetConfig` read).
fn find_missing_configs(current: &[Value], live: &[Value], previous: &[Value]) -> Vec<String> {
    let mut missing = Vec::new();
    let mut seen_ids = HashSet::new();
    for c in live {
        let has_name = c["givenName"].as_str().is_some_and(|s| !s.is_empty());
        let is_paused = c["blocked"] == true;
        if !has_name && !is_paused {
            continue;
        }
        let cid = c["clientId"].as_u64();
        let mac = c["macAddress"].as_str();
        if !current.iter().any(|cur| entry_matches_id(cur, cid, mac)) {
            let lbl = config_entry_label(c);
            if seen_ids.insert(lbl.clone()) {
                missing.push(lbl);
            }
        }
    }
    for prev in previous {
        let cid = prev["clientId"].as_u64();
        let mac = prev["macAddress"].as_str();
        if !current.iter().any(|cur| entry_matches_id(cur, cid, mac)) {
            let lbl = config_entry_label(prev);
            if seen_ids.insert(lbl.clone()) {
                missing.push(lbl);
            }
        }
    }
    missing
}

fn normalized_entry(entry: &Value) -> (String, String, Vec<Value>, String) {
    let mac = entry["macAddress"].as_str().unwrap_or("").to_lowercase();
    let name = entry["givenName"].as_str().unwrap_or("").to_owned();
    let group = entry["groupId"].as_str().unwrap_or("").to_owned();
    let scheds = entry["weeklyBlockSchedules"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    (mac, name, scheds, group)
}

/// Verifies every device other than `target_id` stayed identical between `before` and `after`.
fn find_changed_other_entries(before: &[Value], after: &[Value], target_id: u64) -> Vec<String> {
    let mut changed = Vec::new();
    for old in before {
        let Some(cid) = old["clientId"].as_u64() else {
            continue;
        };
        if cid == target_id {
            continue;
        }
        match after.iter().find(|n| n["clientId"].as_u64() == Some(cid)) {
            None => changed.push(format!("{} (missing)", config_entry_label(old))),
            Some(new) if normalized_entry(old) != normalized_entry(new) => {
                changed.push(format!("{} (changed)", config_entry_label(old)))
            }
            Some(_) => {}
        }
    }
    changed
}

fn lock(overview: &Mutex<Overview>) -> MutexGuard<'_, Overview> {
    overview
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct Worker {
    account: Account,
    live: Shared,
    overview: Arc<Mutex<Overview>>,
    held: TelemetryAccumulator,
    dishes: Vec<Device>,
    showing: Option<String>,
    status_read: Option<Instant>,
    plan_read: Option<Instant>,
    lines: Vec<Arc<ServiceLine>>,
    router: Router,
    /// Its id, or why there is none.
    main_router: Result<String, &'static str>,
    devices_read: Option<Instant>,
    router_read: Option<Instant>,
    router_log_read: Option<Instant>,
    /// Last complete `clientConfigs` seen per router id, kept on disk (`0600`).
    /// Never print or log its contents.
    saved_configs: SavedRouterConfigs,
    /// What the background recorder keeps. Only read here.
    store: Option<Store>,
}

fn due(last: Option<Instant>, every: Duration) -> bool {
    last.is_none_or(|last| last.elapsed() >= every)
}

impl Worker {
    /// Ends when the app lets go of the feed.
    fn run(mut self, asked: &Receiver<WorkerMsg>, wake: &dyn Fn()) {
        while let Ok(msg) = asked.recv() {
            match msg {
                WorkerMsg::Load(asked) => {
                    let mut outcome = self.load(&asked, wake);
                    if asked.network
                        && outcome != Err(CloudError::SignedOut)
                        && due(self.devices_read, DEVICES_EVERY)
                        && self.read_router() == Err(CloudError::SignedOut)
                    {
                        outcome = Err(CloudError::SignedOut);
                    }
                    let mut overview = lock(&self.overview);
                    overview.busy = false;
                    overview.loading &= asked.timed;
                    match &outcome {
                        Ok(()) => {
                            overview.failures = 0;
                            overview.dish_offline_streak = 0;
                            overview.internet_down_streak = 0;
                            overview.dish_unreachable = false;
                            // A real reply from the dish supersedes a stale telemetry cache timestamp.
                            overview.dish_quiet = false;
                            overview.internet_unreachable = false;
                        }
                        Err(CloudError::Device(_)) => {
                            overview.failures += 1;
                            overview.dish_offline_streak += 1;
                            overview.internet_down_streak = 0;
                            overview.internet_unreachable = false;
                            // Do not newly alarm for a dish that was already quiet at launch,
                            // and never clear dish_unreachable just because it crossed the 1h mark.
                            if !overview.dish_quiet && overview.dish_offline_streak >= 3 {
                                overview.dish_unreachable = true;
                            }
                        }
                        Err(CloudError::Unreachable(_)) => {
                            overview.failures += 1;
                            overview.internet_down_streak += 1;
                            overview.dish_offline_streak = 0;
                            overview.internet_unreachable = true;
                        }
                        Err(CloudError::Http { .. }) => {
                            overview.failures += 1;
                            overview.internet_unreachable = false;
                        }
                        Err(_) => {
                            overview.failures += 1;
                        }
                    }
                    overview.finished = Some(Instant::now());
                    overview.signed_out = outcome == Err(CloudError::SignedOut);
                    let (plain, detail) = match &outcome {
                        Ok(()) => (None, None),
                        Err(CloudError::Unreachable(_)) => (
                            Some(
                                "This computer cannot reach Starlink — check your internet connection."
                                    .into(),
                            ),
                            Some(self.describe(outcome.as_ref().unwrap_err())),
                        ),
                        Err(CloudError::Device(_)) => (
                            Some("Your dish isn't answering right now.".into()),
                            Some(self.describe(outcome.as_ref().unwrap_err())),
                        ),
                        Err(CloudError::SignedOut) => (
                            Some("Starlink did not accept the login. Sign in again.".into()),
                            None,
                        ),
                        Err(error) => (
                            Some("Couldn't refresh data from Starlink right now.".into()),
                            Some(self.describe(error)),
                        ),
                    };
                    overview.error = plain;
                    overview.error_detail = detail;
                    drop(overview);
                    wake();
                }
                WorkerMsg::StartSpeedTest {
                    dish_id,
                    router_id,
                    run_id,
                    reply,
                } => {
                    self.run_start_speed_test(dish_id, router_id, run_id, &reply, wake);
                }
                WorkerMsg::PollSpeedTest {
                    dish_id,
                    router_id,
                    run_id,
                    reply,
                } => {
                    self.run_poll_speed_test(dish_id, router_id, run_id, &reply, wake);
                }
                WorkerMsg::SetDevicePaused {
                    dish_id,
                    router_id,
                    client_id,
                    paused,
                    live,
                    safety,
                    reply,
                } => {
                    let out = self.run_device_write(
                        &dish_id,
                        &router_id,
                        client_id,
                        Some(paused),
                        None,
                        &live,
                        &safety,
                    );
                    let _ = reply.send(out);
                    wake();
                }
                WorkerMsg::RenameDevice {
                    dish_id,
                    router_id,
                    client_id,
                    new_name,
                    live,
                    allow_missing,
                    reply,
                } => {
                    let safety = PauseSafety {
                        allow_missing,
                        ..PauseSafety::default()
                    };
                    let out = self.run_device_write(
                        &dish_id,
                        &router_id,
                        client_id,
                        None,
                        Some(&new_name),
                        &live,
                        &safety,
                    );
                    let _ = reply.send(out);
                    wake();
                }
            }
        }
    }

    /// Safe read -> verify completeness & host -> write once -> single read-back confirm.
    /// Never retries a write and never queues changes while unreachable.
    #[allow(clippy::too_many_arguments)]
    fn run_device_write(
        &mut self,
        dish_id: &str,
        router_id: &str,
        client_id: u64,
        paused: Option<bool>,
        new_name: Option<&str>,
        live: &Value,
        safety: &PauseSafety,
    ) -> DeviceWriteOutcome {
        let trimmed_name = new_name.map(str::trim);
        if let Some(name) = trimmed_name
            && name.chars().count() > MAX_DEVICE_NAME_CHARS
        {
            return DeviceWriteOutcome::Failed {
                message: format!(
                    "Device names must be {MAX_DEVICE_NAME_CHARS} characters or fewer."
                ),
                detail: None,
            };
        }

        let offline = {
            let ov = lock(&self.overview);
            ov.dish_unreachable || ov.dish_quiet || ov.internet_unreachable
        };
        if offline {
            return DeviceWriteOutcome::Failed {
                message: "Can't make this change right now — your dish isn't reachable. Nothing was saved to send later.".into(),
                detail: None,
            };
        }
        if self.showing.as_deref() != Some(dish_id) {
            return DeviceWriteOutcome::Failed {
                message: "Cancelled because you switched dishes.".into(),
                detail: None,
            };
        }
        if self.main_router.as_deref() != Ok(router_id) {
            return DeviceWriteOutcome::Failed {
                message: self
                    .main_router
                    .clone()
                    .err()
                    .unwrap_or("This dish's main router changed.")
                    .into(),
                detail: None,
            };
        }

        // 0. Before even reading router config, refuse to pause if this computer is unknown
        // or the target is this computer (re-checked again right before sending).
        if paused == Some(true) {
            let fresh_host = crate::device_prefs::detect_host_identity();
            let all_protected = crate::device_prefs::host_key_set(
                &self.router.clients,
                &fresh_host,
                safety.chosen_host.as_deref(),
                &safety.joined,
            );
            let any_connected_is_host = self.router.clients.iter().any(|c| {
                let k = usage_key(c["clientId"].as_u64(), c["macAddress"].as_str());
                all_protected.contains(&k) || safety.protected_keys.contains(&k)
            });
            let target_key = usage_key(Some(client_id), live["macAddress"].as_str());
            if safety.protected_keys.contains(&target_key)
                || all_protected.contains(&target_key)
                || client_is_host(live, &fresh_host)
            {
                return DeviceWriteOutcome::Failed {
                    message: format!(
                        "Refused to pause {} — pausing yourself would disconnect Uplook.",
                        crate::device_prefs::HOST_LONG_LABEL
                    ),
                    detail: None,
                };
            }
            if !any_connected_is_host {
                return DeviceWriteOutcome::Failed {
                    message: format!(
                        "Refused to pause — Uplook doesn't know which connected device is {}. Pick it on Network first.",
                        crate::device_prefs::HOST_THIS_LOWER
                    ),
                    detail: None,
                };
            }
        }

        let redact = |s: String| {
            s.replace(router_id, "the router")
                .replace(dish_id, "the dish")
        };
        // 1. Pre-write read immediately before sending.
        let before = match self.account.router_config(router_id) {
            Ok(cfg) => cfg,
            Err(CloudError::SignedOut) => {
                lock(&self.overview).signed_out = true;
                return DeviceWriteOutcome::SignedOut;
            }
            Err(err) => {
                return DeviceWriteOutcome::Failed {
                    message: "Couldn't read current router settings, so nothing was changed."
                        .into(),
                    detail: Some(redact(err.to_string())),
                };
            }
        };
        if !router_config_is_complete(&before) {
            return DeviceWriteOutcome::Failed {
                message: "Router settings looked incomplete, so nothing was changed.".into(),
                detail: None,
            };
        }

        // Re-check dish switch after pre-read so a switch mid-write never sends to the wrong dish.
        if self.showing.as_deref() != Some(dish_id) || self.main_router.as_deref() != Ok(router_id)
        {
            return DeviceWriteOutcome::Failed {
                message: "Cancelled because you switched dishes.".into(),
                detail: None,
            };
        }

        // 2. Compare `before["clientConfigs"]` against live devices and persisted saved list.
        let raw_list_present =
            matches!(before.get("clientConfigs"), Some(Value::Array(items)) if !items.is_empty());
        let before_entries: Vec<Value> = before["clientConfigs"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let previous: Vec<Value> = self.saved_configs.get(router_id).to_vec();
        // Always stop and ask when clientConfigs is missing, null, or empty — even if nothing else looks wrong.
        if !raw_list_present && !safety.allow_missing {
            let missing = find_missing_configs(&[], &self.router.clients, &previous);
            let msg = if missing.is_empty() {
                "The router reported no saved device settings. Continuing could erase saved names and schedules on your router.".into()
            } else {
                format!(
                    "The router reported no saved device settings. Continuing could erase saved names and schedules on your router (expected: {}).",
                    missing.join(", ")
                )
            };
            return DeviceWriteOutcome::NeedsConfirmMissing {
                message: msg,
                missing,
                client_id,
                paused,
                new_name: trimmed_name.map(str::to_owned),
                live: live.clone(),
            };
        }
        let missing = find_missing_configs(&before_entries, &self.router.clients, &previous);
        if !missing.is_empty() && !safety.allow_missing {
            let noun = if missing.len() == 1 {
                "entry"
            } else {
                "entries"
            };
            let msg = format!(
                "The router's saved device list is missing {} {noun} that Uplook expected ({}). Saving now could erase their names or schedules if the list was cut short.",
                missing.len(),
                missing.join(", ")
            );
            return DeviceWriteOutcome::NeedsConfirmMissing {
                message: msg,
                missing,
                client_id,
                paused,
                new_name: trimmed_name.map(str::to_owned),
                live: live.clone(),
            };
        }
        // Persist every complete config read immediately (not only after a confirmed write).
        // Never replaces with a shorter list unless the user chose "Save anyway".
        if !before_entries.is_empty() {
            self.saved_configs
                .update(router_id, &before_entries, safety.allow_missing);
        }

        // 3. Re-detect this computer's addresses RIGHT before sending a pause.
        if paused == Some(true) {
            let fresh_host = crate::device_prefs::detect_host_identity();
            let all_protected = crate::device_prefs::host_key_set(
                &self.router.clients,
                &fresh_host,
                safety.chosen_host.as_deref(),
                &safety.joined,
            );
            let target_key = usage_key(Some(client_id), live["macAddress"].as_str());
            let config_entry = before_entries
                .iter()
                .find(|c| c["clientId"].as_u64() == Some(client_id));
            let any_connected_is_host = self.router.clients.iter().any(|c| {
                let k = usage_key(c["clientId"].as_u64(), c["macAddress"].as_str());
                all_protected.contains(&k) || safety.protected_keys.contains(&k)
            });
            let is_self = safety.protected_keys.contains(&target_key)
                || all_protected.contains(&target_key)
                || client_is_host(live, &fresh_host)
                || config_entry.is_some_and(|c| client_is_host(c, &fresh_host));
            if is_self {
                return DeviceWriteOutcome::Failed {
                    message: format!(
                        "Refused to pause {} — pausing yourself would disconnect Uplook.",
                        crate::device_prefs::HOST_LONG_LABEL
                    ),
                    detail: None,
                };
            }
            if !any_connected_is_host {
                return DeviceWriteOutcome::Failed {
                    message: format!(
                        "Refused to pause — Uplook doesn't know which connected device is {}. Pick it on Network first.",
                        crate::device_prefs::HOST_THIS_LOWER
                    ),
                    detail: None,
                };
            }
        }

        // 4. Single narrow write (NEVER retried automatically).
        let write_res = if let Some(want_paused) = paused {
            self.account
                .set_device_paused(router_id, &before, client_id, want_paused, live)
        } else if let Some(name) = trimmed_name {
            self.account
                .rename_device(router_id, &before, client_id, name, live)
        } else {
            return DeviceWriteOutcome::Failed {
                message: "Nothing to change.".into(),
                detail: None,
            };
        };

        let mut ambiguous_kind: Option<&'static str> = None;
        let mut expired_after_send = false;
        if let Err(err) = write_res {
            match err {
                CloudError::Unreachable(_) => {
                    ambiguous_kind = Some("connection");
                }
                CloudError::Http {
                    status: 502..=504, ..
                } => {
                    ambiguous_kind = Some("timeout");
                }
                CloudError::Unreadable(_) => {
                    ambiguous_kind = Some("unreadable");
                }
                CloudError::Device(dev) if matches!(dev.http_status, Some(502..=504)) => {
                    ambiguous_kind = Some("timeout");
                }
                CloudError::Device(dev) if dev.grpc_status == 14.0 || dev.grpc_status == 4.0 => {
                    ambiguous_kind = Some("timeout");
                }
                CloudError::Device(dev)
                    if dev.grpc_status == 2.0
                        && matches!(dev.http_status, None | Some(200..=299)) =>
                {
                    ambiguous_kind = Some("unreadable");
                }
                CloudError::SignedOut => {
                    ambiguous_kind = Some("expired");
                    expired_after_send = true;
                }
                CloudError::Device(dev) if dev.http_status.is_some() => {
                    return DeviceWriteOutcome::Failed {
                        message:
                            "Couldn't apply the change right now. Nothing was saved to send later."
                                .into(),
                        detail: Some(redact(dev.to_string())),
                    };
                }
                CloudError::Device(dev) => {
                    let msg = if dev.grpc_status == 10.0 {
                        "The router's device list changed while saving, so the change wasn't applied. Try again."
                    } else {
                        "Your router refused this change."
                    };
                    return DeviceWriteOutcome::Failed {
                        message: msg.into(),
                        detail: Some(redact(dev.to_string())),
                    };
                }
                other => {
                    return DeviceWriteOutcome::Failed {
                        message:
                            "Couldn't apply the change right now. Nothing was saved to send later."
                                .into(),
                        detail: Some(redact(other.to_string())),
                    };
                }
            }
        }

        // 5. Single approved read-back (also runs on lost reply / timeout / status 14 / expired login).
        let after = match self.account.router_config(router_id) {
            Ok(cfg) => cfg,
            Err(CloudError::SignedOut) => {
                lock(&self.overview).signed_out = true;
                return DeviceWriteOutcome::Failed {
                    message: "Uplook couldn't confirm whether this changed because your login expired. Sign in again and check Network.".into(),
                    detail: None,
                };
            }
            Err(err) => {
                if expired_after_send {
                    lock(&self.overview).signed_out = true;
                }
                let msg = if ambiguous_kind.is_some() {
                    "Uplook couldn't confirm whether this changed. Check Network before trying again."
                } else {
                    "The change was sent, but Uplook couldn't confirm it with your router. Check Network before trying again."
                };
                return DeviceWriteOutcome::Failed {
                    message: msg.into(),
                    detail: Some(redact(err.to_string())),
                };
            }
        };

        let after_entries: Vec<Value> = after["clientConfigs"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if expired_after_send {
            lock(&self.overview).signed_out = true;
        }
        let entry = after_entries
            .iter()
            .find(|c| c["clientId"].as_u64() == Some(client_id));
        let confirmed = match (paused, trimmed_name, entry) {
            (Some(want_paused), _, Some(c)) => {
                let is_blocked = c["weeklyBlockSchedules"]
                    .as_array()
                    .is_some_and(|s| s.iter().any(|x| x["groupId"] == "_permanent"));
                is_blocked == want_paused
            }
            (Some(false), _, None) => true,
            (_, Some(want_name), Some(c)) => c["givenName"].as_str() == Some(want_name),
            _ => false,
        };
        // Compare names and schedules ONLY with the read made just before the write (`before_entries`).
        // Use the saved list from disk (`previous`) only to spot missing devices, and do not warn
        // about ones the user already accepted with "Save anyway".
        let mut changed_others =
            find_changed_other_entries(&before_entries, &after_entries, client_id);
        if !safety.allow_missing {
            for old in &previous {
                let cid = old["clientId"].as_u64();
                if cid == Some(client_id) {
                    continue;
                }
                let mac = old["macAddress"].as_str();
                if cid.is_none() && mac.is_none_or(str::is_empty) {
                    continue;
                }
                if !after_entries.iter().any(|n| entry_matches_id(n, cid, mac)) {
                    let label = format!("{} (missing)", config_entry_label(old));
                    if !changed_others.contains(&label) {
                        changed_others.push(label);
                    }
                }
            }
        }

        // Update the persisted list if this read-back is complete (or user allowed shorter).
        if !after_entries.is_empty() || safety.allow_missing {
            self.saved_configs
                .update(router_id, &after_entries, safety.allow_missing);
        }

        if !confirmed {
            let mut msg = match ambiguous_kind {
                Some("connection") => {
                    "Connection dropped before the router replied, and a check shows the change did not take effect."
                        .to_owned()
                }
                Some("timeout") => {
                    "The request timed out while waiting, and a check shows the change did not take effect."
                        .to_owned()
                }
                Some("unreadable") => {
                    "Couldn't read the router's reply, and a check shows the change did not take effect."
                        .to_owned()
                }
                Some("expired") => {
                    "Your login expired while saving, and a check shows the change did not take effect."
                        .to_owned()
                }
                _ => "The router accepted the request, but the change did not take effect."
                    .to_owned(),
            };
            if !changed_others.is_empty() {
                msg.push_str(&format!(
                    " Warning: another device's saved settings changed unexpectedly ({}). Check your Starlink app.",
                    changed_others.join(", ")
                ));
            }
            return DeviceWriteOutcome::NoEffect { message: msg };
        }

        // 7. Update cached live client only after the router confirmed it.
        if let Some(client) = self
            .router
            .clients
            .iter_mut()
            .find(|c| c["clientId"].as_u64() == Some(client_id))
        {
            if let Some(want_paused) = paused {
                client["blocked"] = Value::Bool(want_paused);
            }
            if let Some(want_name) = trimmed_name {
                client["givenName"] = Value::String(want_name.to_owned());
            }
        }
        lock(&self.overview).router = Arc::new(self.router.clone());

        let base_msg = match (paused, trimmed_name, ambiguous_kind) {
            (Some(true), _, Some("timeout")) => {
                "The request timed out while waiting, but your router confirmed the device is paused."
                    .to_owned()
            }
            (Some(false), _, Some("timeout")) => {
                "The request timed out while waiting, but your router confirmed the device is unpaused."
                    .to_owned()
            }
            (_, Some(n), Some("timeout")) => {
                format!("The request timed out while waiting, but your router confirmed the name \"{n}\".")
            }
            (Some(true), _, Some("unreadable")) => {
                "Couldn't read the router's reply, but your router confirmed the device is paused."
                    .to_owned()
            }
            (Some(false), _, Some("unreadable")) => {
                "Couldn't read the router's reply, but your router confirmed the device is unpaused."
                    .to_owned()
            }
            (_, Some(n), Some("unreadable")) => {
                format!("Couldn't read the router's reply, but your router confirmed the name \"{n}\".")
            }
            (Some(true), _, Some(_)) => {
                "Connection dropped while waiting, but your router confirmed the device is paused."
                    .to_owned()
            }
            (Some(false), _, Some(_)) => {
                "Connection dropped while waiting, but your router confirmed the device is unpaused."
                    .to_owned()
            }
            (_, Some(n), Some(_)) => {
                format!("Connection dropped while waiting, but your router confirmed the name \"{n}\".")
            }
            (Some(true), _, None) => "Device paused (confirmed by your router).".to_owned(),
            (Some(false), _, None) => "Device unpaused (confirmed by your router).".to_owned(),
            (_, Some(n), None) => format!("Renamed to \"{n}\" (confirmed by your router)."),
            _ => "Change confirmed by your router.".to_owned(),
        };

        if !changed_others.is_empty() {
            DeviceWriteOutcome::ConfirmedWithWarning {
                message: format!(
                    "{base_msg} Warning: another device's saved settings changed unexpectedly ({}). Check your Starlink app.",
                    changed_others.join(", ")
                ),
            }
        } else {
            DeviceWriteOutcome::Confirmed { message: base_msg }
        }
    }

    fn run_start_speed_test(
        &mut self,
        dish_id: String,
        router_id: String,
        run_id: u64,
        reply: &Sender<SpeedTestReply>,
        wake: &dyn Fn(),
    ) {
        let outcome = if self.showing.as_deref() != Some(dish_id.as_str()) {
            SpeedTestOutcome::Failed("Cancelled because you switched dishes.".into())
        } else if self.main_router.as_deref() != Ok(router_id.as_str()) {
            SpeedTestOutcome::Failed(
                self.main_router
                    .clone()
                    .err()
                    .unwrap_or("This dish's main router changed.")
                    .into(),
            )
        } else {
            match self.account.start_speed_test(&router_id) {
                Ok(()) => SpeedTestOutcome::Started,
                Err(CloudError::SignedOut) => {
                    lock(&self.overview).signed_out = true;
                    SpeedTestOutcome::Failed("Starlink did not accept the login.".into())
                }
                Err(CloudError::Device(err)) => {
                    let msg = err.to_string().replace(&router_id, "the router");
                    SpeedTestOutcome::Failed(format!("Your router refused the speed test: {msg}"))
                }
                Err(err) => SpeedTestOutcome::Failed(err.to_string()),
            }
        };
        let _ = reply.send(SpeedTestReply {
            dish_id,
            run_id,
            outcome,
        });
        wake();
    }

    fn run_poll_speed_test(
        &mut self,
        dish_id: String,
        router_id: String,
        run_id: u64,
        reply: &Sender<SpeedTestReply>,
        wake: &dyn Fn(),
    ) {
        let outcome = if self.showing.as_deref() != Some(dish_id.as_str())
            || self.main_router.as_deref() != Ok(router_id.as_str())
        {
            SpeedTestOutcome::Failed("Cancelled because you switched dishes.".into())
        } else {
            match self.account.read(&router_id, Read::SpeedTestStatus) {
                Ok(value) => SpeedTestOutcome::Status(value),
                Err(CloudError::SignedOut) => {
                    lock(&self.overview).signed_out = true;
                    SpeedTestOutcome::SignedOut
                }
                Err(CloudError::Device(err)) => {
                    let msg = err.to_string().replace(&router_id, "the router");
                    SpeedTestOutcome::Failed(format!("Could not read speed test status: {msg}"))
                }
                Err(err) => SpeedTestOutcome::Failed(err.to_string()),
            }
        };
        let _ = reply.send(SpeedTestReply {
            dish_id,
            run_id,
            outcome,
        });
        wake();
    }

    /// A device's refusal can quote its id, which has no place on screen.
    fn describe(&self, error: &CloudError) -> String {
        let text = error.to_string();
        match (error, &self.showing) {
            (CloudError::Device(_), Some(id)) => {
                format!("Your dish did not answer: {}", text.replace(id, "the dish"))
            }
            _ => text,
        }
    }

    fn load(&mut self, asked: &Load, wake: &dyn Fn()) -> Result<(), CloudError> {
        if asked.timed
            && !due(self.status_read, STATUS_EVERY)
            && let Some(id) = self.showing.clone()
        {
            return self.read_history(&id, None);
        }
        // The list can come back in another order, so hold on to the dish itself.
        let wanted = self.dishes.get(asked.dish).map(|dish| dish.id.clone());
        let mut dishes = self.account.devices()?;
        dishes.retain(|device| device.kind == DeviceKind::Dish);
        dishes.sort_by(|a, b| b.reported_ms.total_cmp(&a.reported_ms));
        self.dishes = dishes;
        let chosen = self
            .dishes
            .iter()
            .position(|dish| Some(&dish.id) == wanted.as_ref())
            .unwrap_or(0);
        let Some(dish) = self.dishes.get(chosen).cloned() else {
            return Err(CloudError::Unreadable("your account lists no dish"));
        };
        if self.showing.as_ref() != Some(&dish.id) {
            self.showing = Some(dish.id.clone());
            self.held = TelemetryAccumulator::new(RETENTION_MS);
            *self.live.read() = Default::default();
            self.status_read = None;
            self.router = Router::default();
            self.main_router = Err("Your dish has not named its router yet.");
            self.devices_read = None;
            self.router_read = None;
            self.router_log_read = None;
            let mut overview = lock(&self.overview);
            overview.loaded_ms = None;
            overview.dish = Some(dish.id.clone());
            overview.past_events = Arc::default();
            overview.skies = Arc::default();
            overview.main_router = Err("Your dish has not named its router yet.".into());
            overview.router = Arc::default();
            overview.plan = self.plan_of(&dish.id);
            overview.dish_offline_streak = 0;
            overview.internet_down_streak = 0;
            overview.dish_unreachable = false;
            overview.dish_quiet = dish_is_quiet(dish.reported_ms, now_ms());
            overview.internet_unreachable = false;
        }
        {
            let of = |column: &str| dish.get(column).and_then(number);
            let mut overview = lock(&self.overview);
            overview.reported_ms = self.dishes.iter().map(|dish| dish.reported_ms).collect();
            overview.dish_names = self
                .dishes
                .iter()
                .map(|d| self.dish_name_of(&d.id))
                .collect();
            overview.chosen = chosen;
            overview.dish_quiet = dish_is_quiet(dish.reported_ms, now_ms());
            overview.uptime_s = of("Uptime");
            overview.signal_quality = of("SignalQuality");
        }
        wake();

        // The rest still loads when the dish itself does not answer.
        let asked_dish = self.ask_dish(&dish.id, wake);
        if !asked.timed || due(self.plan_read, PLAN_EVERY) {
            self.lines = self
                .account
                .service_lines()?
                .into_iter()
                .map(Arc::new)
                .collect();
            self.plan_read = Some(Instant::now());
            let mut overview = lock(&self.overview);
            overview.plan = self.plan_of(&dish.id);
            overview.dish_names = self
                .dishes
                .iter()
                .map(|d| self.dish_name_of(&d.id))
                .collect();
        }
        asked_dish
    }

    fn plan_of(&self, dish: &str) -> Option<Arc<ServiceLine>> {
        let theirs = self.lines.iter().find(|line| line.serves(dish));
        let only = self.lines.first().filter(|_| self.lines.len() == 1);
        theirs.or(only).cloned()
    }

    fn dish_name_of(&self, dish: &str) -> Option<String> {
        self.plan_of(dish).and_then(|line| line.dish_name(dish))
    }

    fn read_history(&mut self, id: &str, status: Option<Value>) -> Result<(), CloudError> {
        let history = self.account.read(id, Read::DishHistory)?;
        // Longer ago than the dish remembers: the recorder may have what is between.
        let newest = self.held.samples().last().map_or(0.0, |s| s.timestamp_ms);
        if now_ms() - newest > DISH_REMEMBERS_MS
            && let Some(store) = &self.store
            && let Ok(kept) = store.samples(id, now_ms() - RETENTION_MS)
            && kept
                .last()
                .is_some_and(|sample| sample.timestamp_ms > newest)
        {
            self.held = TelemetryAccumulator::new(RETENTION_MS);
            self.held.seed(&kept);
        }
        self.live.record(&mut self.held, &history, status);
        lock(&self.overview).loaded_ms = Some(now_ms());
        Ok(())
    }

    fn ask_dish(&mut self, id: &str, wake: &dyn Fn()) -> Result<(), CloudError> {
        let status = self.account.read(id, Read::DishStatus)?;
        // Now, while the times it gives its routers are fresh.
        self.main_router = main_router(&status);
        lock(&self.overview).main_router = self.main_router.clone().map_err(str::to_owned);
        self.read_history(id, Some(status))?;
        self.status_read = Some(Instant::now());
        if let Some(store) = &self.store {
            let (events, skies) = (store.events(id), store.skies(id));
            let mut overview = lock(&self.overview);
            overview.past_events = Arc::new(events.unwrap_or_default());
            overview.skies = Arc::new(skies.unwrap_or_default());
        }
        wake();
        // Once per dish: it changes over hours, and it is the largest reply.
        if self.live.read().obstruction.is_none() {
            let map = self.account.read(id, Read::ObstructionMap)?;
            self.live.read().obstruction = Some(Arc::new(map));
        }
        Ok(())
    }

    /// Only a refused login is an error here. A router that does not answer says so on
    /// its own page, and the dish carries on.
    fn read_router(&mut self) -> Result<(), CloudError> {
        self.devices_read = Some(Instant::now());
        let outcome = match self.main_router.clone() {
            Ok(id) => self.ask_router(&id),
            Err(why) => {
                self.router.problem = Some(why.into());
                Ok(())
            }
        };
        match &outcome {
            Err(CloudError::SignedOut) => return outcome,
            // The reason can quote its id.
            Err(CloudError::Device(_)) => {
                self.router.problem = Some("Your router did not answer.".into());
            }
            Err(error) => self.router.problem = Some(error.to_string()),
            Ok(()) => {}
        }
        lock(&self.overview).router = Arc::new(self.router.clone());
        Ok(())
    }

    fn ask_router(&mut self, id: &str) -> Result<(), CloudError> {
        let mut reply = self.account.read(id, Read::RouterClients)?;
        let clients_index_info = format_index_info(&reply);
        let now = now_ms();
        let router = &mut self.router;
        router.problem = None;
        router.read_ms = Some(now);
        router.clients = match reply["clients"].take() {
            Value::Array(clients) => clients,
            _ => Vec::new(),
        };
        let main_diag = format_client_diag(&router.clients, &clients_index_info);
        if let (Some(store), Some(dish)) = (&self.store, &self.showing) {
            router.usage = Usage::read(store, dish);
        }
        if due(self.router_read, ROUTER_EVERY) {
            self.router_read = Some(Instant::now());
            self.router.status = self.account.read(id, Read::RouterStatus)?;
            self.router.status_read_ms = Some(now_ms());
            // Some firmware refuses this one through the account. The rest still counts.
            if self.router.radios_problem.is_none() {
                match self.account.read(id, Read::RouterRadios) {
                    Ok(radios) => self.router.radios = radios,
                    Err(CloudError::Device(error)) => {
                        let why = format!("code {}, {}", error.grpc_status, error.message);
                        self.router.radios_problem = Some(why.replace(id, "the router"));
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        let status_clients = self.router.status["clients"].as_array();
        let status_diag = match status_clients {
            Some(list) => format_client_diag(list, &format_index_info(&self.router.status)),
            None if self.router.status.is_object() => "no clients field".to_owned(),
            None => "status not read yet".to_owned(),
        };
        // The status carries a list too, which stands in when the first names no device.
        let router = &mut self.router;
        router.clients_from_status = false;
        if !router.clients.iter().any(is_device)
            && let Some(listed) = router.status["clients"].as_array()
            && listed.iter().any(is_device)
        {
            router.clients = listed.clone();
            router.clients_from_status = true;
        }
        let recorded = router.usage.devices.len();
        router.clients_diag = format!(
            "RouterClients: {main_diag}\nRouterStatus: {status_diag}\nUsed fallback: {}\nSaved monthly device rows: {recorded}",
            if router.clients_from_status {
                "yes"
            } else {
                "no"
            },
        );
        for client in &router.clients {
            let (down, up) = network::rates(client);
            let speeds = router.speeds.entry(network::key(client)).or_default();
            speeds.push(TelemetrySample {
                timestamp_ms: now,
                latency_ms: None,
                drop_rate: f64::NAN,
                downlink_bps: down * 1e6,
                uplink_bps: up * 1e6,
                power_w: 0.0,
                router_latency_ms: None,
                router_ping_success_percent: None,
            });
        }
        router.speeds.retain(|_, speeds| {
            speeds.retain(|speed| now - speed.timestamp_ms <= SPEEDS_KEPT_MS);
            !speeds.is_empty()
        });
        if due(self.router_log_read, ROUTER_LOG_EVERY) {
            self.router_log_read = Some(Instant::now());
            let history = self.account.read(id, Read::RouterHistory)?;
            self.router.events = decode_wifi_history_events(&history).ok();
        }
        Ok(())
    }
}
