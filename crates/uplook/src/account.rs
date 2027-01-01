//! What the signed-in Starlink account says about the user's dish. Each load asks the
//! dish through Starlink, so it repeats only while the window is there to be read.

use crate::feed::{RETENTION_MS, Shared, now_ms};
use crate::insights::{Glance, cycle_forecast};
use crate::login::Login;
use crate::network;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
pub use uplook_cloud::DeviceWriteOutcome;
use uplook_cloud::{
    Account, CloudError, Device, DeviceKind, DeviceWriteRequest, LOCK_TIMEOUT,
    MESH_LIST_UNREADABLE, Read, SavedMeshConfigs, SavedRouterConfigs, ServiceLine, Session,
    SnowMeltMode, WriteHooks, bypassed_router, execute_device_write, main_router, number,
};
use uplook_core::client_rates::usage_key;
use uplook_core::telemetry::{
    OutageEvent, TelemetryAccumulator, TelemetrySample, decode_wifi_history_events,
};
use uplook_recorder::dish_settings::{DishConfigState, parse_dish_config, save_dish_config};
use uplook_recorder::host::client_matches_host;
use uplook_recorder::{SkySnapshot, SpeedTestResult, Store, Usage, is_device, notify};

/// The cadence the user asked for, and the dish's own over a local network. Each asks
/// only for the history, which holds every second since the last. Do not shorten it.
const LIVE_EVERY: Duration = Duration::from_secs(5);
/// Everything that moves slower than that: the dish's status and last report.
const STATUS_EVERY: Duration = Duration::from_secs(60);
/// The longest wait after a failure while the dish is being aimed.
const AIM_RETRY_EVERY: Duration = Duration::from_secs(10);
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
    /// Each dish's ID (matching `reported_ms`).
    pub dish_ids: Vec<String>,
    /// What the account's list says of every dish, in the same order.
    pub glances: Arc<Vec<Glance>>,
    pub chosen: usize,
    pub dish: Option<String>,
    /// Dish ID the user most recently requested (set synchronously on switch).
    pub requested_dish_id: Option<String>,
    /// What the recorder kept of its log.
    pub past_events: Arc<Vec<OutageEvent>>,
    /// Hourly copies of its map, oldest first.
    pub skies: Arc<Vec<SkySnapshot>>,
    pub uptime_s: Option<f64>,
    pub signal_quality: Option<f64>,
    /// Approximate H3 cell index already returned in telemetry (`H3CellId`), kept out of logs and debug data.
    pub h3_cell_id: Option<Value>,
    /// The chosen dish's main router id, or a plain-language reason there is none.
    pub main_router: Result<String, String>,
    /// The chosen dish's bypassed router id, used only by Router settings to turn bypass off.
    pub bypassed_router: Option<String>,
    pub router: Arc<Router>,
    /// The plan the chosen dish is on.
    pub plan: Option<Arc<ServiceLine>>,
    pub loaded_ms: Option<f64>,
    /// When the dish's status, which holds its aim, was last read.
    pub status_ms: Option<f64>,
    /// The last try to read that status failed.
    pub status_failed: bool,
    /// The sky map the Setup Helper asked for.
    pub map_read: MapRead,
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
    /// True while a router write is waiting on another process's lock.
    pub write_waiting_lock: bool,
    /// When the last load ended, however it went.
    finished: Option<Instant>,
}

/// Where a sky map the user asked for has got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapRead {
    Idle,
    Asking,
    Done,
    Failed,
}

impl Default for Overview {
    fn default() -> Self {
        Self {
            loading: false,
            busy: false,
            failures: 0,
            reported_ms: Vec::new(),
            dish_names: Vec::new(),
            dish_ids: Vec::new(),
            glances: Arc::default(),
            chosen: 0,
            dish: None,
            requested_dish_id: None,
            past_events: Arc::default(),
            skies: Arc::default(),
            uptime_s: None,
            signal_quality: None,
            h3_cell_id: None,
            main_router: Err("Your dish has not named its router yet.".into()),
            bypassed_router: None,
            router: Arc::default(),
            plan: None,
            loaded_ms: None,
            status_ms: None,
            status_failed: false,
            map_read: MapRead::Idle,
            error: None,
            error_detail: None,
            dish_offline_streak: 0,
            internet_down_streak: 0,
            dish_unreachable: false,
            dish_quiet: false,
            internet_unreachable: false,
            signed_out: false,
            write_waiting_lock: false,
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

#[derive(Default)]
pub struct PauseSafety {
    pub protected_keys: HashSet<String>,
    pub chosen_host: Option<String>,
    pub joined: Vec<(String, String)>,
    pub allow_missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DishConfigChange {
    SnowMelt(SnowMeltMode),
    SleepSchedule {
        enabled: Option<bool>,
        start_utc_minutes: Option<u32>,
        duration_minutes: Option<u32>,
    },
    UpdateWindow(u32),
    UpdateDeferral(bool),
}

#[derive(Debug, Clone)]
pub enum DishConfigReadOutcome {
    Loaded {
        dish_id: String,
        config: DishConfigState,
        read_ms: f64,
    },
    DishSwitched,
    SignedOut,
    Failed {
        dish_id: String,
        message: String,
    },
}

#[derive(Debug, Clone)]
pub enum DishConfigWriteOutcome {
    Saved {
        dish_id: String,
        config: DishConfigState,
        read_ms: f64,
    },
    NoEffect {
        dish_id: String,
        config: DishConfigState,
        read_ms: f64,
        message: String,
    },
    Unconfirmed {
        dish_id: String,
        read_back: Option<DishConfigState>,
        read_ms: Option<f64>,
        message: String,
    },
    Refused {
        dish_id: String,
        message: String,
    },
    DishSwitched,
}

enum WorkerMsg {
    Load(Load),
    StartSpeedTest {
        dish_id: String,
        router_id: String,
        run_id: u64,
        reply: Sender<SpeedTestReply>,
    },
    KeepSpeedTest {
        dish_id: String,
        result: SpeedTestResult,
    },
    PollSpeedTest {
        dish_id: String,
        router_id: String,
        run_id: u64,
        reply: Sender<SpeedTestReply>,
    },
    RefreshObstructionMap {
        dish_id: String,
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
    ReleaseRuleDevices {
        folder: PathBuf,
        devices: Vec<uplook_recorder::rules::RulePausedDevice>,
        reply: Sender<uplook_recorder::rules::ReleaseBatchResult>,
    },
    ReadDishConfig {
        dish_id: String,
        reply: Sender<DishConfigReadOutcome>,
    },
    WriteDishConfig {
        dish_id: String,
        change: DishConfigChange,
        reply: Sender<DishConfigWriteOutcome>,
    },
    RunMaintenance {
        dish_id: String,
        dish_name: String,
        action: MaintenanceAction,
        baseline_uptime_s: Option<f64>,
        reply: Sender<MaintenanceOutcome>,
    },
    ReadRouterConfig {
        dish_id: String,
        router_id: String,
        reply: Sender<RouterConfigReadOutcome>,
    },
    RenameMeshNode {
        dish_id: String,
        dish_name: String,
        router_id: String,
        node_id: String,
        display_name: String,
        allow_missing: bool,
        reply: Sender<RouterConfigWriteOutcome>,
    },
    SetCustomDns {
        dish_id: String,
        dish_name: String,
        router_id: String,
        nameservers: Vec<String>,
        reply: Sender<RouterConfigWriteOutcome>,
    },
    UpdateWifiNetworks {
        dish_id: String,
        dish_name: String,
        router_id: String,
        opened_networks: Vec<Value>,
        secrets: WifiSecrets,
        password_changed: bool,
        subnet_changed: bool,
        reply: Sender<RouterConfigWriteOutcome>,
    },
    SetBypassMode {
        dish_id: String,
        dish_name: String,
        router_id: String,
        enabled: bool,
        reply: Sender<RouterConfigWriteOutcome>,
    },
    SuspendStore {
        ack: Sender<()>,
    },
    ResumeStore {
        ack: Sender<()>,
    },
}

struct WifiSecrets {
    update: Value,
    change: uplook_core::router_networks::NetworkChange,
}

impl Drop for WifiSecrets {
    fn drop(&mut self) {
        scrub_wifi_secrets(&mut self.update, &mut self.change);
    }
}

fn scrub_wifi_secrets(upd: &mut Value, chg: &mut uplook_core::router_networks::NetworkChange) {
    fn zero(s: &mut String) {
        // SAFETY: `Vec::as_mut_ptr` has provenance for `0..cap`; wiping with 0 and clearing
        // leaves an empty valid UTF-8 `String`.
        unsafe {
            let vec = s.as_mut_vec();
            let cap = vec.capacity();
            if cap > 0 {
                let ptr = vec.as_mut_ptr();
                for i in 0..cap {
                    std::ptr::write_volatile(ptr.add(i), 0);
                }
                std::sync::atomic::compiler_fence(Ordering::SeqCst);
            }
            vec.clear();
        }
        s.shrink_to_fit();
    }
    if let Some(arr) = upd
        .get_mut("currentPasswords")
        .and_then(Value::as_array_mut)
    {
        for item in arr {
            if let Some(Value::String(pw)) = item.get_mut("password") {
                zero(pw);
            }
        }
    }
    if let Some(Value::String(pw)) = upd.get_mut("change").and_then(|c| c.get_mut("password")) {
        zero(pw);
    }
    match chg {
        uplook_core::router_networks::NetworkChange::Edit { password, .. }
        | uplook_core::router_networks::NetworkChange::Add { password, .. } => {
            zero(password);
        }
        uplook_core::router_networks::NetworkChange::Remove { .. } => {}
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeshNodeInfo {
    pub id: String,
    pub display_name: String,
    pub auth_label: String,
}

#[derive(Debug, Clone, Default)]
pub struct RouterConfigState {
    pub country_code: Option<String>,
    pub nameservers: Vec<String>,
    /// `None` if `meshConfigs` was absent from the reply (missing is not proof of empty).
    pub mesh_configs: Option<serde_json::Map<String, Value>>,
    pub mesh_nodes: Vec<MeshNodeInfo>,
    /// `None` if `networks` was absent from the reply (missing is not proof of empty).
    pub networks: Option<Vec<Value>>,
    pub bypass_mode: bool,
}

#[derive(Debug, Clone)]
pub enum RouterConfigReadOutcome {
    Loaded {
        dish_id: String,
        router_id: String,
        config: RouterConfigState,
    },
    DishSwitched,
    SignedOut,
    Failed {
        dish_id: String,
        message: String,
    },
}

#[derive(Debug, Clone)]
pub enum RouterConfigWriteOutcome {
    Saved {
        dish_id: String,
        dish_name: String,
        config: RouterConfigState,
        message: String,
    },
    NeedsConfirmMissingMesh {
        dish_id: String,
        dish_name: String,
        router_id: String,
        node_id: String,
        display_name: String,
        message: String,
        can_send_anyway: bool,
    },
    NoEffect {
        dish_id: String,
        dish_name: String,
        config: RouterConfigState,
        message: String,
    },
    Unconfirmed {
        dish_id: String,
        dish_name: String,
        read_back: Option<RouterConfigState>,
        message: String,
    },
    Refused {
        dish_id: String,
        dish_name: String,
        message: String,
    },
    DishSwitched {
        dish_id: String,
        dish_name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaintenanceAction {
    RebootDish,
    ClearObstructionMap,
    RebootRouter { router_id: String },
}

#[derive(Debug, Clone)]
pub enum MaintenanceOutcome {
    Sent { dish_name: String, message: String },
    Unconfirmed { dish_name: String, message: String },
    Refused { dish_name: String, message: String },
    Cancelled { dish_name: String, message: String },
}

struct Load {
    /// Its ID. A place in the list can change while the message waits.
    dish: Option<String>,
    timed: bool,
    /// The router's page is showing.
    network: bool,
}

/// Cloneable handle to close and reopen `AccountFeed`'s SQLite connection during restore.
#[derive(Clone)]
pub struct StoreHandle {
    load: Sender<WorkerMsg>,
}

impl StoreHandle {
    /// Close the worker's SQLite handle before restoring a backup. Returns an error on timeout.
    pub fn suspend(&self) -> Result<(), String> {
        let (tx, rx) = channel();
        if self.load.send(WorkerMsg::SuspendStore { ack: tx }).is_err() {
            return Ok(());
        }
        rx.recv_timeout(Duration::from_secs(5)).map_err(|_| {
            "Uplook is busy talking to Starlink. Try restoring again in a moment.".into()
        })
    }

    /// Reopen the worker's SQLite handle and reload saved configs and history views after restore.
    pub fn resume(&self) {
        let (tx, rx) = channel();
        if self.load.send(WorkerMsg::ResumeStore { ack: tx }).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(5));
        }
    }
}

pub struct AccountFeed {
    /// The chosen dish's readings, in the form the dashboard draws.
    pub live: Shared,
    overview: Arc<Mutex<Overview>>,
    load: Sender<WorkerMsg>,
    /// The Setup Helper's Aim step is showing, so the dish's status is read with its history.
    aiming: Arc<AtomicBool>,
}

impl AccountFeed {
    pub fn start(login: Login, wake: impl Fn() + Send + 'static) -> Self {
        let account = uplook_recorder::account(login.session, login.vault);
        let folder = uplook_recorder::folder().ok();
        let store = folder.as_deref().and_then(|dir| Store::open(dir).ok());
        Self::spawn(account, store, folder, wake)
    }

    /// Connect strictly to a local fake Starlink on `127.0.0.1:<port>` for manual viewing.
    pub fn start_local(port: u16, wake: impl Fn() + Send + 'static) -> Self {
        let session = Session::new(vec![("Starlink.Com.Sso".into(), "fake-local".into())]);
        let account = Account::against_local(session, port);
        Self::spawn(account, None, None, wake)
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
            aiming: Arc::default(),
        };
        let worker = Worker {
            account,
            live: feed.live.clone(),
            overview: feed.overview.clone(),
            aiming: feed.aiming.clone(),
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
            saved_configs: SavedRouterConfigs::load(configs_folder.clone()),
            saved_mesh_configs: SavedMeshConfigs::load(configs_folder),
            store,
        };
        std::thread::spawn(move || worker.run(&asked, &wake));
        feed.load(None);
        feed
    }

    /// The dish on show, as Starlink names it.
    pub fn dish(&self) -> Option<String> {
        self.overview().dish.clone()
    }

    pub fn overview(&self) -> MutexGuard<'_, Overview> {
        lock(&self.overview)
    }

    /// Load a dish by its ID. Implicit refreshes are ignored while one is loading,
    /// while explicit dish switches are always queued so pending writes can see the switch.
    pub fn load(&self, dish: Option<String>) {
        let mut overview = self.overview();
        if let Some(target_id) = dish {
            let sent = self
                .load
                .send(WorkerMsg::Load(Load {
                    dish: Some(target_id.clone()),
                    timed: false,
                    network: false,
                }))
                .is_ok();
            if sent {
                if let Some(idx) = overview.dish_ids.iter().position(|id| id == &target_id) {
                    overview.chosen = idx;
                }
                overview.requested_dish_id = Some(target_id);
                overview.loading = true;
                overview.busy = true;
            }
            return;
        }
        if !overview.loading {
            overview.loading = self
                .load
                .send(WorkerMsg::Load(Load {
                    dish: None,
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

    pub fn release_rule_devices(
        &self,
        folder: PathBuf,
        devices: Vec<uplook_recorder::rules::RulePausedDevice>,
        reply: Sender<uplook_recorder::rules::ReleaseBatchResult>,
    ) {
        let _ = self.load.send(WorkerMsg::ReleaseRuleDevices {
            folder,
            devices,
            reply,
        });
    }

    /// Keep a finished speed test with the dish's history.
    pub fn keep_speed_test(&self, dish_id: String, result: SpeedTestResult) {
        let _ = self.load.send(WorkerMsg::KeepSpeedTest { dish_id, result });
    }

    /// Read `dishGetConfig` once when Dish settings opens (user-initiated only).
    pub fn read_dish_config(&self, dish_id: String, reply: Sender<DishConfigReadOutcome>) {
        let _ = self.load.send(WorkerMsg::ReadDishConfig { dish_id, reply });
    }

    /// Apply one narrow dish settings change (`dishSetConfig`, sent at most once) and
    /// read `dishGetConfig` back once to verify.
    pub fn write_dish_config(
        &self,
        dish_id: String,
        change: DishConfigChange,
        reply: Sender<DishConfigWriteOutcome>,
    ) {
        let _ = self.load.send(WorkerMsg::WriteDishConfig {
            dish_id,
            change,
            reply,
        });
    }

    /// Run one user-confirmed maintenance action (sent at most once, never retried).
    pub fn run_maintenance(
        &self,
        dish_id: String,
        dish_name: String,
        action: MaintenanceAction,
        baseline_uptime_s: Option<f64>,
        reply: Sender<MaintenanceOutcome>,
    ) {
        let _ = self.load.send(WorkerMsg::RunMaintenance {
            dish_id,
            dish_name,
            action,
            baseline_uptime_s,
            reply,
        });
    }

    /// Read `wifiGetConfig` once when Router settings opens (user-initiated only).
    pub fn read_router_config(
        &self,
        dish_id: String,
        router_id: String,
        reply: Sender<RouterConfigReadOutcome>,
    ) {
        let _ = self.load.send(WorkerMsg::ReadRouterConfig {
            dish_id,
            router_id,
            reply,
        });
    }

    /// Rename one mesh node on the selected dish's main router (lock -> pre-read ->
    /// missing-node guard -> single write -> single check afterward).
    #[allow(clippy::too_many_arguments)]
    pub fn rename_mesh_node(
        &self,
        dish_id: String,
        dish_name: String,
        router_id: String,
        node_id: String,
        display_name: String,
        allow_missing: bool,
        reply: Sender<RouterConfigWriteOutcome>,
    ) {
        let _ = self.load.send(WorkerMsg::RenameMeshNode {
            dish_id,
            dish_name,
            router_id,
            node_id,
            display_name,
            allow_missing,
            reply,
        });
    }

    /// Set custom DNS nameservers (up to 4 valid IP addresses) or turn custom DNS off
    /// (empty list for Automatic / Starlink DNS). Holds `router-write.lock` across
    /// pre-read -> single write -> single check afterward.
    pub fn set_custom_dns(
        &self,
        dish_id: String,
        dish_name: String,
        router_id: String,
        nameservers: Vec<String>,
        reply: Sender<RouterConfigWriteOutcome>,
    ) {
        let _ = self.load.send(WorkerMsg::SetCustomDns {
            dish_id,
            dish_name,
            router_id,
            nameservers,
            reply,
        });
    }

    /// Update WiFi networks (rename, password, subnet, add, remove). Holds `router-write.lock`,
    /// verifies networks did not change since the form opened, sends once, waits 45 seconds
    /// without contacting the router, then reads `wifiGetConfig` once.
    #[allow(clippy::too_many_arguments)]
    pub fn update_wifi_networks(
        &self,
        dish_id: String,
        dish_name: String,
        router_id: String,
        opened_networks: Vec<Value>,
        update: Value,
        change: uplook_core::router_networks::NetworkChange,
        password_changed: bool,
        subnet_changed: bool,
        reply: Sender<RouterConfigWriteOutcome>,
    ) {
        let _ = self.load.send(WorkerMsg::UpdateWifiNetworks {
            dish_id,
            dish_name,
            router_id,
            opened_networks,
            secrets: WifiSecrets { update, change },
            password_changed,
            subnet_changed,
            reply,
        });
    }

    /// Change router bypass mode (read -> write once -> read-back).
    pub fn set_bypass_mode(
        &self,
        dish_id: String,
        dish_name: String,
        router_id: String,
        enabled: bool,
        reply: Sender<RouterConfigWriteOutcome>,
    ) {
        let _ = self.load.send(WorkerMsg::SetBypassMode {
            dish_id,
            dish_name,
            router_id,
            enabled,
            reply,
        });
    }

    /// While the Setup Helper's Aim step is showing, each timed load reads the dish's status
    /// too. The worker looks when it starts a load, so leaving the step drops a waiting read.
    pub fn set_aiming(&self, aiming: bool) {
        self.aiming.store(aiming, Ordering::Relaxed);
    }

    /// One `dishGetObstructionMap` read when Setup Helper's Sky step opens or Refresh is clicked.
    pub fn refresh_obstruction_map(&self, dish_id: String) {
        let mut overview = self.overview();
        if overview.map_read != MapRead::Asking
            && self
                .load
                .send(WorkerMsg::RefreshObstructionMap { dish_id })
                .is_ok()
        {
            overview.map_read = MapRead::Asking;
        }
    }

    /// Handle for suspending and resuming the worker's SQLite store from a background thread.
    pub fn store_handle(&self) -> StoreHandle {
        StoreHandle {
            load: self.load.clone(),
        }
    }

    /// Call while the window can be seen. Loads when it is time, and returns how long
    /// to wait before calling again.
    pub fn keep_live(&self, network: bool) -> Duration {
        let mut overview = self.overview();
        let Some(finished) = overview.finished.filter(|_| !overview.busy) else {
            return LIVE_EVERY;
        };
        // Someone standing at the dish is waiting on it, so look again sooner.
        let longest = if self.aiming.load(Ordering::Relaxed) {
            AIM_RETRY_EVERY
        } else {
            STATUS_EVERY
        };
        let every = (LIVE_EVERY * 2u32.pow(overview.failures.min(4))).min(longest);
        if let Some(left) = every
            .checked_sub(finished.elapsed())
            .filter(|d| !d.is_zero())
        {
            return left;
        }
        let dish = overview
            .requested_dish_id
            .clone()
            .or_else(|| overview.dish.clone());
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

fn lock(overview: &Mutex<Overview>) -> MutexGuard<'_, Overview> {
    overview
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct Worker {
    account: Account,
    live: Shared,
    overview: Arc<Mutex<Overview>>,
    aiming: Arc<AtomicBool>,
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
    /// Last complete `meshConfigs` seen per router id, kept on disk (`0600`).
    saved_mesh_configs: SavedMeshConfigs,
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
                WorkerMsg::KeepSpeedTest { dish_id, result } => {
                    if let Some(store) = &self.store {
                        let _ = store.add_speed_test(&dish_id, &result);
                    }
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
                        wake,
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
                        wake,
                    );
                    let _ = reply.send(out);
                    wake();
                }
                WorkerMsg::ReleaseRuleDevices {
                    folder,
                    devices,
                    reply,
                } => {
                    let out = uplook_recorder::rules::release_devices_now(
                        &mut self.account,
                        &folder,
                        &devices,
                    );
                    let _ = reply.send(out);
                    wake();
                }
                WorkerMsg::ReadDishConfig { dish_id, reply } => {
                    let out = self.run_read_dish_config(dish_id);
                    let _ = reply.send(out);
                    wake();
                }
                WorkerMsg::WriteDishConfig {
                    dish_id,
                    change,
                    reply,
                } => {
                    let out = self.run_write_dish_config(dish_id, change);
                    let _ = reply.send(out);
                    wake();
                }
                WorkerMsg::RunMaintenance {
                    dish_id,
                    dish_name,
                    action,
                    baseline_uptime_s,
                    reply,
                } => {
                    let out =
                        self.run_maintenance_action(dish_id, dish_name, action, baseline_uptime_s);
                    let _ = reply.send(out);
                    wake();
                }
                WorkerMsg::ReadRouterConfig {
                    dish_id,
                    router_id,
                    reply,
                } => {
                    let out = self.run_read_router_config(dish_id, router_id);
                    let _ = reply.send(out);
                    wake();
                }
                WorkerMsg::RenameMeshNode {
                    dish_id,
                    dish_name,
                    router_id,
                    node_id,
                    display_name,
                    allow_missing,
                    reply,
                } => {
                    let out = self.run_rename_mesh_node(
                        dish_id,
                        dish_name,
                        router_id,
                        node_id,
                        display_name,
                        allow_missing,
                    );
                    let _ = reply.send(out);
                    wake();
                }
                WorkerMsg::SetCustomDns {
                    dish_id,
                    dish_name,
                    router_id,
                    nameservers,
                    reply,
                } => {
                    let out = self.run_set_custom_dns(dish_id, dish_name, router_id, nameservers);
                    let _ = reply.send(out);
                    wake();
                }
                WorkerMsg::UpdateWifiNetworks {
                    dish_id,
                    dish_name,
                    router_id,
                    opened_networks,
                    mut secrets,
                    password_changed,
                    subnet_changed,
                    reply,
                } => {
                    let update = std::mem::take(&mut secrets.update);
                    let change = std::mem::replace(
                        &mut secrets.change,
                        uplook_core::router_networks::NetworkChange::Remove {
                            domain: String::new(),
                        },
                    );
                    let out = self.run_update_wifi_networks(
                        dish_id,
                        dish_name,
                        router_id,
                        opened_networks,
                        update,
                        change,
                        password_changed,
                        subnet_changed,
                    );
                    let _ = reply.send(out);
                    wake();
                }
                WorkerMsg::SetBypassMode {
                    dish_id,
                    dish_name,
                    router_id,
                    enabled,
                    reply,
                } => {
                    let out = self.run_set_bypass_mode(dish_id, dish_name, router_id, enabled);
                    let _ = reply.send(out);
                    wake();
                }
                WorkerMsg::RefreshObstructionMap { dish_id } => {
                    let map_read = if self.dish_still_selected(&dish_id) {
                        match self.account.read(&dish_id, Read::ObstructionMap) {
                            Ok(map) => {
                                self.live.read().obstruction = Some(Arc::new(map));
                                MapRead::Done
                            }
                            Err(error) => {
                                if error == CloudError::SignedOut {
                                    lock(&self.overview).signed_out = true;
                                }
                                MapRead::Failed
                            }
                        }
                    } else {
                        MapRead::Idle
                    };
                    lock(&self.overview).map_read = map_read;
                    wake();
                }
                WorkerMsg::SuspendStore { ack } => {
                    self.store = None;
                    let _ = ack.send(());
                }
                WorkerMsg::ResumeStore { ack } => {
                    self.saved_configs.reload();
                    if let Some(dir) = self.saved_configs.folder() {
                        self.store = Store::open(dir).ok();
                    }
                    if let (Some(store), Some(id)) = (&self.store, &self.showing) {
                        let events = store.events(id).unwrap_or_default();
                        let skies = store.skies(id).unwrap_or_default();
                        let usage = Usage::read(store, id);
                        self.router.usage = usage.clone();
                        let mut overview = lock(&self.overview);
                        overview.past_events = Arc::new(events);
                        overview.skies = Arc::new(skies);
                        let mut router = (*overview.router).clone();
                        router.usage = usage;
                        overview.router = Arc::new(router);
                    }
                    wake();
                    let _ = ack.send(());
                }
            }
        }
    }

    fn dish_still_selected(&self, dish_id: &str) -> bool {
        self.showing.as_deref() == Some(dish_id)
            && lock(&self.overview)
                .requested_dish_id
                .as_deref()
                .is_none_or(|req| req == dish_id)
    }

    fn save_dish_config_cache(&self, dish_id: &str, cfg: &DishConfigState, read_ms: f64) {
        if let Some(folder) = self.saved_configs.folder() {
            let _ = save_dish_config(folder, dish_id, cfg, read_ms);
        }
    }

    fn run_read_dish_config(&mut self, dish_id: String) -> DishConfigReadOutcome {
        if !self.dish_still_selected(&dish_id) {
            return DishConfigReadOutcome::DishSwitched;
        }
        match self.account.dish_config(&dish_id) {
            Ok(raw) => match parse_dish_config(&raw) {
                Some(config) => {
                    let read_ms = now_ms();
                    self.save_dish_config_cache(&dish_id, &config, read_ms);
                    DishConfigReadOutcome::Loaded {
                        dish_id,
                        config,
                        read_ms,
                    }
                }
                None => DishConfigReadOutcome::Failed {
                    dish_id,
                    message: "The dish returned an unreadable configuration.".into(),
                },
            },
            Err(CloudError::SignedOut) => {
                lock(&self.overview).signed_out = true;
                DishConfigReadOutcome::SignedOut
            }
            Err(err) => DishConfigReadOutcome::Failed {
                dish_id,
                message: self.describe(&err),
            },
        }
    }

    fn run_write_dish_config(
        &mut self,
        dish_id: String,
        change: DishConfigChange,
    ) -> DishConfigWriteOutcome {
        if !self.dish_still_selected(&dish_id) {
            return DishConfigWriteOutcome::DishSwitched;
        }
        // Check login BEFORE sending anything so we can honestly say nothing was sent.
        if lock(&self.overview).signed_out
            || matches!(self.account.ensure_signed_in(), Err(CloudError::SignedOut))
        {
            lock(&self.overview).signed_out = true;
            return DishConfigWriteOutcome::Refused {
                dish_id,
                message: "Your Starlink login expired. Nothing was sent. Sign in again.".into(),
            };
        }
        if !self.dish_still_selected(&dish_id) {
            return DishConfigWriteOutcome::DishSwitched;
        }
        let write_result = match &change {
            DishConfigChange::SnowMelt(mode) => self.account.set_snow_melt_mode(&dish_id, *mode),
            DishConfigChange::SleepSchedule {
                enabled,
                start_utc_minutes,
                duration_minutes,
            } => self.account.set_sleep_schedule_changes(
                &dish_id,
                *enabled,
                *start_utc_minutes,
                *duration_minutes,
            ),
            DishConfigChange::UpdateWindow(hour) => self.account.set_update_window(&dish_id, *hour),
            DishConfigChange::UpdateDeferral(enabled) => {
                self.account.set_update_deferral(&dish_id, *enabled)
            }
        };
        let mut expired_after_send = false;
        let write_err = match write_result {
            Ok(_) => None,
            // Match `router_write.rs`: ambiguous/lost errors always do one read-back and never resend.
            Err(CloudError::Unreachable(_)) | Err(CloudError::Unreadable(_)) => {
                Some("No reply arrived from your dish.")
            }
            Err(CloudError::Device(dev)) if matches!(dev.http_status, Some(502..=504)) => {
                Some("The connection timed out waiting for a reply.")
            }
            Err(CloudError::Device(dev)) if dev.grpc_status == 14.0 || dev.grpc_status == 4.0 => {
                Some("The dish did not answer in time.")
            }
            Err(CloudError::Device(dev))
                if dev.grpc_status == 2.0 && matches!(dev.http_status, None | Some(200..=299)) =>
            {
                Some("The reply from your dish could not be read.")
            }
            Err(CloudError::SignedOut) => {
                lock(&self.overview).signed_out = true;
                expired_after_send = true;
                Some("Your Starlink login expired after sending this change.")
            }
            Err(CloudError::Device(dev)) if dev.http_status.is_some() => {
                let _ = dev;
                return DishConfigWriteOutcome::Refused {
                    dish_id,
                    message:
                        "Couldn't apply this change right now. Nothing was saved to send later."
                            .into(),
                };
            }
            Err(CloudError::Device(_)) => {
                return DishConfigWriteOutcome::Refused {
                    dish_id,
                    message: "Your dish refused this change.".into(),
                };
            }
            Err(CloudError::Http {
                status: 502..=504, ..
            }) => Some("The connection timed out waiting for a reply."),
            Err(CloudError::Rejected(why)) => {
                return DishConfigWriteOutcome::Refused {
                    dish_id,
                    message: format!("{why}. Nothing was sent."),
                };
            }
            Err(CloudError::Http { .. }) => {
                return DishConfigWriteOutcome::Refused {
                    dish_id,
                    message:
                        "Couldn't apply this change right now. Nothing was saved to send later."
                            .into(),
                };
            }
        };

        if expired_after_send {
            return DishConfigWriteOutcome::Unconfirmed {
                dish_id,
                read_back: None,
                read_ms: None,
                message: "Your Starlink login expired after sending this change, so the change may have been applied. Sign in again to check.".into(),
            };
        }

        // Never resend the write. If the user switched dishes after sending, don't claim it was
        // cancelled and don't read the other dish's config as proof.
        if !self.dish_still_selected(&dish_id) {
            let msg = match write_err {
                None => {
                    "Sent, but you switched dishes before Uplook could check the result.".to_owned()
                }
                Some(reason) => {
                    format!("Sent ({reason}), and you switched dishes before Uplook could check.")
                }
            };
            return DishConfigWriteOutcome::Unconfirmed {
                dish_id,
                read_back: None,
                read_ms: None,
                message: msg,
            };
        }
        let read_back = self.account.dish_config(&dish_id);
        match (write_err, read_back) {
            (None, Ok(raw)) => {
                let Some(config) = parse_dish_config(&raw) else {
                    return DishConfigWriteOutcome::Unconfirmed {
                        dish_id,
                        read_back: None,
                        read_ms: None,
                        message:
                            "Uplook couldn't confirm this change because the dish's reply could not be read."
                                .into(),
                    };
                };
                let read_ms = now_ms();
                self.save_dish_config_cache(&dish_id, &config, read_ms);
                if verify_dish_change(&change, &config) {
                    DishConfigWriteOutcome::Saved {
                        dish_id,
                        config,
                        read_ms,
                    }
                } else {
                    DishConfigWriteOutcome::NoEffect {
                        dish_id,
                        config,
                        read_ms,
                        message:
                            "The dish accepted this change, but it still shows the previous setting."
                                .into(),
                    }
                }
            }
            (None, Err(CloudError::SignedOut)) | (Some(_), Err(CloudError::SignedOut)) => {
                lock(&self.overview).signed_out = true;
                DishConfigWriteOutcome::Unconfirmed {
                    dish_id,
                    read_back: None,
                    read_ms: None,
                    message: "Your Starlink login expired after sending this change, so the change may have been applied. Sign in again to check.".into(),
                }
            }
            (None, Err(_)) => DishConfigWriteOutcome::Unconfirmed {
                dish_id,
                read_back: None,
                read_ms: None,
                message:
                    "Uplook couldn't confirm this change because the dish couldn't be checked afterward."
                        .into(),
            },
            (Some(reason), Ok(raw)) => {
                let parsed = parse_dish_config(&raw);
                let read_ms = parsed.as_ref().map(|_| now_ms());
                if let (Some(cfg), Some(ms)) = (&parsed, read_ms) {
                    self.save_dish_config_cache(&dish_id, cfg, ms);
                }
                let finding = match &parsed {
                    Some(cfg) if verify_dish_change(&change, cfg) => {
                        "Checking afterward shows the new setting."
                    }
                    Some(_) => "Checking afterward still shows the previous setting.",
                    None => "The dish's reply could not be read.",
                };
                DishConfigWriteOutcome::Unconfirmed {
                    dish_id,
                    read_back: parsed,
                    read_ms,
                    message: format!("Uplook couldn't confirm this. {reason} {finding}"),
                }
            }
            (Some(reason), Err(_)) => DishConfigWriteOutcome::Unconfirmed {
                dish_id,
                read_back: None,
                read_ms: None,
                message: format!(
                    "Uplook couldn't confirm this. {reason} Checking afterward also failed."
                ),
            },
        }
    }

    fn run_maintenance_action(
        &mut self,
        dish_id: String,
        dish_name: String,
        action: MaintenanceAction,
        baseline_uptime_s: Option<f64>,
    ) -> MaintenanceOutcome {
        if !self.dish_still_selected(&dish_id) {
            return MaintenanceOutcome::Cancelled {
                dish_name,
                message: "Cancelled because you switched dishes.".into(),
            };
        }

        // Router reboot uses the shared cross-process lock so it cannot collide with rules.
        let _router_lock = if matches!(action, MaintenanceAction::RebootRouter { .. }) {
            let folder = match self.saved_configs.folder() {
                Some(f) => f.to_path_buf(),
                None => {
                    return MaintenanceOutcome::Refused {
                        dish_name,
                        message: "Could not open the router write lock folder.".into(),
                    };
                }
            };
            let ov = Arc::clone(&self.overview);
            match uplook_cloud::acquire_router_lock(
                &folder,
                uplook_cloud::LOCK_TIMEOUT,
                |waiting| {
                    lock(&ov).write_waiting_lock = waiting;
                },
            ) {
                Ok(guard) => Some(guard),
                Err(uplook_cloud::LockError::TimedOut) => {
                    return MaintenanceOutcome::Refused {
                        dish_name,
                        message: "Timed out waiting for a rule to finish after 30 seconds. Nothing was sent.".into(),
                    };
                }
                Err(err) => {
                    return MaintenanceOutcome::Refused {
                        dish_name,
                        message: format!("Could not lock router writes: {err}"),
                    };
                }
            }
        } else {
            None
        };
        if let MaintenanceAction::RebootRouter { ref router_id } = action
            && self.main_router.as_deref() != Ok(router_id.as_str())
        {
            return MaintenanceOutcome::Refused {
                dish_name,
                message:
                    "This dish's main router changed. Refresh and try again. Nothing was sent."
                        .into(),
            };
        }

        // Re-check dish selection after waiting for lock.
        if !self.dish_still_selected(&dish_id) {
            return MaintenanceOutcome::Cancelled {
                dish_name,
                message: "Cancelled because you switched dishes.".into(),
            };
        }

        // Check login BEFORE sending anything so we can honestly say nothing was sent.
        if lock(&self.overview).signed_out
            || matches!(self.account.ensure_signed_in(), Err(CloudError::SignedOut))
        {
            lock(&self.overview).signed_out = true;
            return MaintenanceOutcome::Refused {
                dish_name,
                message: "Your Starlink login expired. Nothing was sent. Sign in again.".into(),
            };
        }

        // Save pending dish reboot BEFORE sending so even a crash/lost reply suppresses alerts for 10 min.
        let is_dish_reboot = matches!(action, MaintenanceAction::RebootDish);
        if is_dish_reboot && let Some(folder) = self.saved_configs.folder() {
            let _ = uplook_recorder::dish_settings::record_reboot_started(
                folder,
                &dish_id,
                now_ms(),
                baseline_uptime_s,
            );
        }

        let res = match &action {
            MaintenanceAction::RebootDish => self.account.reboot_dish(&dish_id),
            MaintenanceAction::ClearObstructionMap => self.account.clear_obstruction_map(&dish_id),
            MaintenanceAction::RebootRouter { router_id } => self.account.reboot_router(router_id),
        };

        let clear_pending = |this: &Self| {
            if is_dish_reboot && let Some(folder) = this.saved_configs.folder() {
                uplook_recorder::dish_settings::clear_reboot(folder, &dish_id);
            }
        };

        match res {
            Ok(_) => {
                let message = match &action {
                    MaintenanceAction::RebootDish => {
                        "Reboot sent. Uplook will show when it is back online."
                    }
                    MaintenanceAction::ClearObstructionMap => {
                        "Obstruction map reset. The dish will rebuild it over the next several hours."
                    }
                    MaintenanceAction::RebootRouter { .. } => {
                        "Router reboot sent. WiFi and wired internet will pause for about 1 to 2 minutes."
                    }
                };
                MaintenanceOutcome::Sent {
                    dish_name,
                    message: message.into(),
                }
            }
            Err(CloudError::SignedOut) => {
                lock(&self.overview).signed_out = true;
                MaintenanceOutcome::Unconfirmed {
                    dish_name,
                    message: "Your Starlink login expired after sending this action, so it may have been sent. Sign in again to check.".into(),
                }
            }
            Err(CloudError::Unreachable(_)) | Err(CloudError::Unreadable(_)) => {
                MaintenanceOutcome::Unconfirmed {
                    dish_name,
                    message: "Uplook couldn't confirm this. No reply arrived; Uplook did not send it again.".into(),
                }
            }
            Err(CloudError::Device(dev)) if matches!(dev.http_status, Some(502..=504)) => {
                MaintenanceOutcome::Unconfirmed {
                    dish_name,
                    message: "Uplook couldn't confirm this. The connection timed out; Uplook did not send it again.".into(),
                }
            }
            Err(CloudError::Device(dev)) if dev.grpc_status == 14.0 || dev.grpc_status == 4.0 => {
                MaintenanceOutcome::Unconfirmed {
                    dish_name,
                    message: "Uplook couldn't confirm this. The device did not answer in time; Uplook did not send it again.".into(),
                }
            }
            Err(CloudError::Device(dev))
                if dev.grpc_status == 2.0 && matches!(dev.http_status, None | Some(200..=299)) =>
            {
                MaintenanceOutcome::Unconfirmed {
                    dish_name,
                    message: "Uplook couldn't confirm this. The reply could not be read; Uplook did not send it again.".into(),
                }
            }
            Err(CloudError::Http {
                status: 502..=504, ..
            }) => MaintenanceOutcome::Unconfirmed {
                dish_name,
                message: "Uplook couldn't confirm this. The connection timed out; Uplook did not send it again.".into(),
            },
            // Only real permission denial (gRPC 7 / HTTP 403) or unsupported request (gRPC 12 / HTTP 405, 501).
            Err(CloudError::Device(dev))
                if matches!(dev.grpc_status as i64, 7 | 12)
                    || matches!(dev.http_status, Some(403 | 405 | 501)) =>
            {
                clear_pending(self);
                MaintenanceOutcome::Refused {
                    dish_name,
                    message: "Starlink doesn't allow this through your account.".into(),
                }
            }
            Err(CloudError::Http {
                status: 403 | 405 | 501,
                ..
            }) => {
                clear_pending(self);
                MaintenanceOutcome::Refused {
                    dish_name,
                    message: "Starlink doesn't allow this through your account.".into(),
                }
            }
            Err(CloudError::Rejected(why)) => {
                clear_pending(self);
                MaintenanceOutcome::Refused {
                    dish_name,
                    message: format!("{why}. Nothing was sent."),
                }
            }
            Err(CloudError::Device(_)) | Err(CloudError::Http { .. }) => {
                clear_pending(self);
                MaintenanceOutcome::Refused {
                    dish_name,
                    message: "Couldn't do this right now. Nothing was saved to try again later."
                        .into(),
                }
            }
        }
    }

    fn run_read_router_config(
        &mut self,
        dish_id: String,
        router_id: String,
    ) -> RouterConfigReadOutcome {
        if !self.dish_still_selected(&dish_id) {
            return RouterConfigReadOutcome::DishSwitched;
        }
        match self.account.router_config(&router_id) {
            Ok(raw) => match parse_router_config(&raw) {
                Some(config) => {
                    if let Some(ref map) = config.mesh_configs
                        && !map.is_empty()
                    {
                        self.saved_mesh_configs.update(&router_id, map, false);
                    }
                    RouterConfigReadOutcome::Loaded {
                        dish_id,
                        router_id,
                        config,
                    }
                }
                None => RouterConfigReadOutcome::Failed {
                    dish_id,
                    message: "The router returned settings that could not be read.".into(),
                },
            },
            Err(CloudError::SignedOut) => {
                lock(&self.overview).signed_out = true;
                RouterConfigReadOutcome::SignedOut
            }
            Err(_) => RouterConfigReadOutcome::Failed {
                dish_id,
                message: "Could not read settings from your router right now.".into(),
            },
        }
    }

    fn acquire_router_settings_lock(
        &self,
    ) -> Result<Option<uplook_cloud::RouterWriteGuard>, String> {
        let Some(folder) = self.saved_configs.folder() else {
            return Ok(None);
        };
        let ov = Arc::clone(&self.overview);
        match uplook_cloud::acquire_router_lock(folder, LOCK_TIMEOUT, |waiting| {
            lock(&ov).write_waiting_lock = waiting;
        }) {
            Ok(guard) => Ok(Some(guard)),
            Err(uplook_cloud::LockError::TimedOut) => Err(
                "Timed out waiting for a rule to finish after 30 seconds. Nothing was sent.".into(),
            ),
            Err(_) => {
                Err("Could not pause other router changes right now. Nothing was sent.".into())
            }
        }
    }

    fn classify_router_write_error(
        &self,
        res: Result<Value, CloudError>,
    ) -> Result<Option<&'static str>, (bool, String)> {
        match res {
            Ok(_) => Ok(None),
            Err(CloudError::Unreachable(_)) | Err(CloudError::Unreadable(_)) => {
                Ok(Some("No reply arrived from your router."))
            }
            Err(CloudError::Device(dev)) if matches!(dev.http_status, Some(502..=504)) => {
                Ok(Some("The connection timed out waiting for a reply."))
            }
            Err(CloudError::Device(dev)) if dev.grpc_status == 14.0 || dev.grpc_status == 4.0 => {
                Ok(Some("Your router did not answer in time."))
            }
            Err(CloudError::Device(dev))
                if dev.grpc_status == 2.0 && matches!(dev.http_status, None | Some(200..=299)) =>
            {
                Ok(Some("The reply from your router could not be read."))
            }
            Err(CloudError::SignedOut) => {
                lock(&self.overview).signed_out = true;
                Err((
                    true,
                    "Your Starlink login expired after sending this change, so it may have been applied. Sign in again to check.".into(),
                ))
            }
            Err(CloudError::Device(dev)) if dev.http_status.is_some() => Err((
                false,
                "Couldn't apply this change right now. Nothing was saved to send later.".into(),
            )),
            Err(CloudError::Device(_)) => Err((false, "Your router refused this change.".into())),
            Err(CloudError::Http {
                status: 502..=504, ..
            }) => Ok(Some("The connection timed out waiting for a reply.")),
            Err(CloudError::Rejected(why)) => Err((false, format!("{why}. Nothing was sent."))),
            Err(CloudError::Http { .. }) => Err((
                false,
                "Couldn't apply this change right now. Nothing was saved to send later.".into(),
            )),
        }
    }

    fn run_rename_mesh_node(
        &mut self,
        dish_id: String,
        dish_name: String,
        router_id: String,
        node_id: String,
        display_name: String,
        allow_missing: bool,
    ) -> RouterConfigWriteOutcome {
        let trimmed = display_name.trim().to_owned();
        if uplook_core::router_config::mesh_name_refusal(&trimmed).is_some() {
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message: "Enter a name for this mesh node.".into(),
            };
        }
        if !self.dish_still_selected(&dish_id) {
            return RouterConfigWriteOutcome::DishSwitched { dish_id, dish_name };
        }
        // Hold router-write.lock from the first read to the last.
        let _lock = match self.acquire_router_settings_lock() {
            Ok(g) => g,
            Err(message) => {
                return RouterConfigWriteOutcome::Refused {
                    dish_id,
                    dish_name,
                    message,
                };
            }
        };
        if !self.dish_still_selected(&dish_id) {
            return RouterConfigWriteOutcome::DishSwitched { dish_id, dish_name };
        }
        if self.main_router.as_deref() != Ok(router_id.as_str()) {
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message:
                    "This dish's main router changed. Refresh and try again. Nothing was sent."
                        .into(),
            };
        }
        if lock(&self.overview).signed_out
            || matches!(self.account.ensure_signed_in(), Err(CloudError::SignedOut))
        {
            lock(&self.overview).signed_out = true;
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message: "Your Starlink login expired. Nothing was sent. Sign in again.".into(),
            };
        }
        self.saved_mesh_configs.reload();

        // Pre-read current router config under lock so other mesh nodes are preserved.
        let raw_before = match self.account.router_config(&router_id) {
            Ok(raw) => raw,
            Err(CloudError::SignedOut) => {
                lock(&self.overview).signed_out = true;
                return RouterConfigWriteOutcome::Refused {
                    dish_id,
                    dish_name,
                    message: "Your Starlink login expired. Nothing was sent. Sign in again.".into(),
                };
            }
            Err(_) => {
                return RouterConfigWriteOutcome::Refused {
                    dish_id,
                    dish_name,
                    message: "Could not check your router first. Nothing was sent.".into(),
                };
            }
        };
        let Some(before) = parse_router_config(&raw_before) else {
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message: "Your router returned settings that could not be read. Nothing was sent."
                    .into(),
            };
        };
        let Some(current_map) = before.mesh_configs.clone() else {
            let missing = self
                .saved_mesh_configs
                .get(&router_id)
                .map(|saved| uplook_cloud::find_missing_mesh_nodes(saved, &serde_json::Map::new()))
                .unwrap_or_default();
            let msg = if missing.is_empty() {
                "Your router did not include its mesh node list. Nothing was sent. Try again later."
                    .into()
            } else {
                format!(
                    "Your router did not include its mesh node list ({} missing). Nothing was sent. Try again later.",
                    missing.join(", ")
                )
            };
            return RouterConfigWriteOutcome::NeedsConfirmMissingMesh {
                dish_id,
                dish_name,
                router_id,
                node_id,
                display_name: trimmed,
                message: msg,
                can_send_anyway: false,
            };
        };
        if !current_map.contains_key(&node_id) {
            return RouterConfigWriteOutcome::NeedsConfirmMissingMesh {
                dish_id,
                dish_name,
                router_id,
                node_id,
                display_name: trimmed,
                message: "That mesh node is missing from your router's list right now. Nothing was sent. Try again later.".into(),
                can_send_anyway: false,
            };
        }
        if self.saved_mesh_configs.is_unreadable() {
            if !allow_missing {
                return RouterConfigWriteOutcome::NeedsConfirmMissingMesh {
                    dish_id,
                    dish_name,
                    router_id,
                    node_id,
                    display_name: trimmed,
                    message: MESH_LIST_UNREADABLE.into(),
                    can_send_anyway: true,
                };
            }
            if self.saved_mesh_configs.start_over().is_err() {
                return RouterConfigWriteOutcome::Refused {
                    dish_id,
                    dish_name,
                    message: "Couldn't set the damaged list aside. Nothing was sent.".into(),
                };
            }
        }
        let missing = self
            .saved_mesh_configs
            .missing_nodes(&router_id, &current_map);
        if !allow_missing && !missing.is_empty() {
            let msg = format!(
                "Your router left out: {}. Sending anyway may remove them from the mesh.",
                missing.join(", ")
            );
            return RouterConfigWriteOutcome::NeedsConfirmMissingMesh {
                dish_id,
                dish_name,
                router_id,
                node_id,
                display_name: trimmed,
                message: msg,
                can_send_anyway: true,
            };
        }

        if !self.dish_still_selected(&dish_id) {
            return RouterConfigWriteOutcome::DishSwitched { dish_id, dish_name };
        }
        // Single narrow write (never retried).
        let write_res = self
            .account
            .rename_mesh_node(&router_id, &current_map, &node_id, &trimmed);
        let write_err = match self.classify_router_write_error(write_res) {
            Ok(w) => w,
            Err((true, msg)) => {
                return RouterConfigWriteOutcome::Unconfirmed {
                    dish_id,
                    dish_name,
                    read_back: None,
                    message: msg,
                };
            }
            Err((false, msg)) => {
                return RouterConfigWriteOutcome::Refused {
                    dish_id,
                    dish_name,
                    message: msg,
                };
            }
        };

        if !self.dish_still_selected(&dish_id) {
            let msg = match write_err {
                None => {
                    "Sent, but you switched dishes before Uplook could check the result.".into()
                }
                Some(reason) => {
                    format!("Sent ({reason}), and you switched dishes before Uplook could check.")
                }
            };
            return RouterConfigWriteOutcome::Unconfirmed {
                dish_id,
                dish_name,
                read_back: None,
                message: msg,
            };
        }

        // Single check afterward.
        let check = self.account.router_config(&router_id);
        let verified = |cfg: &RouterConfigState| {
            cfg.mesh_configs
                .as_ref()
                .and_then(|m| m.get(&node_id))
                .and_then(|n| n["displayName"].as_str())
                .map(str::trim)
                == Some(trimmed.as_str())
        };
        let other_nodes_warning = |cfg: &RouterConfigState| -> Option<String> {
            let Some(ref after_map) = cfg.mesh_configs else {
                return Some(
                    "Other mesh nodes couldn't be checked because your router did not return its mesh list."
                        .into(),
                );
            };
            let (missing_after, changed_after) =
                diff_other_mesh_nodes(&current_map, after_map, &node_id);
            let mut parts = Vec::new();
            if !missing_after.is_empty() {
                parts.push(format!("missing: {}", missing_after.join(", ")));
            }
            if !changed_after.is_empty() {
                parts.push(format!("changed: {}", changed_after.join(", ")));
            }
            if parts.is_empty() {
                None
            } else {
                Some(format!(
                    "Warning: other mesh nodes differ from before this change ({}). Check your Starlink app.",
                    parts.join("; ")
                ))
            }
        };
        match (write_err, check) {
            (None, Ok(raw)) => {
                let Some(cfg) = parse_router_config(&raw) else {
                    return RouterConfigWriteOutcome::Unconfirmed {
                        dish_id,
                        dish_name,
                        read_back: None,
                        message: "Uplook couldn't confirm this because your router's reply could not be read.".into(),
                    };
                };
                if let Some(ref map) = cfg.mesh_configs {
                    self.saved_mesh_configs
                        .update(&router_id, map, allow_missing);
                }
                let other_warn = other_nodes_warning(&cfg);
                if verified(&cfg) {
                    if let Some(warn) = other_warn {
                        RouterConfigWriteOutcome::Unconfirmed {
                            dish_id,
                            dish_name,
                            read_back: Some(cfg),
                            message: format!("Renamed to \"{trimmed}\". {warn}"),
                        }
                    } else {
                        RouterConfigWriteOutcome::Saved {
                            dish_id,
                            dish_name,
                            config: cfg,
                            message: format!("Saved mesh node name \"{trimmed}\"."),
                        }
                    }
                } else {
                    let base = "Your router accepted this change, but it still shows the previous mesh node name.";
                    if let Some(warn) = other_warn {
                        RouterConfigWriteOutcome::Unconfirmed {
                            dish_id,
                            dish_name,
                            read_back: Some(cfg),
                            message: format!("{base} {warn}"),
                        }
                    } else {
                        RouterConfigWriteOutcome::NoEffect {
                            dish_id,
                            dish_name,
                            config: cfg,
                            message: base.into(),
                        }
                    }
                }
            }
            (_, Err(CloudError::SignedOut)) => {
                lock(&self.overview).signed_out = true;
                RouterConfigWriteOutcome::Unconfirmed {
                    dish_id,
                    dish_name,
                    read_back: None,
                    message: "Your Starlink login expired after sending this change, so it may have been applied. Sign in again to check.".into(),
                }
            }
            (None, Err(_)) => RouterConfigWriteOutcome::Unconfirmed {
                dish_id,
                dish_name,
                read_back: None,
                message: "Uplook couldn't confirm this because your router couldn't be checked afterward.".into(),
            },
            (Some(reason), Ok(raw)) => {
                let parsed = parse_router_config(&raw);
                let other_warn = parsed.as_ref().and_then(other_nodes_warning);
                if let Some(ref cfg) = parsed
                    && let Some(ref map) = cfg.mesh_configs
                {
                    self.saved_mesh_configs
                        .update(&router_id, map, allow_missing);
                }
                let finding = match &parsed {
                    Some(cfg) if verified(cfg) => "Checking afterward shows the new mesh node name.",
                    Some(_) => "Checking afterward still shows the previous mesh node name.",
                    None => "Your router's reply could not be read.",
                };
                let msg = match other_warn {
                    Some(warn) => format!("Uplook couldn't confirm this. {reason} {finding} {warn}"),
                    None => format!("Uplook couldn't confirm this. {reason} {finding}"),
                };
                RouterConfigWriteOutcome::Unconfirmed {
                    dish_id,
                    dish_name,
                    read_back: parsed,
                    message: msg,
                }
            }
            (Some(reason), Err(_)) => RouterConfigWriteOutcome::Unconfirmed {
                dish_id,
                dish_name,
                read_back: None,
                message: format!(
                    "Uplook couldn't confirm this. {reason} Checking afterward also failed."
                ),
            },
        }
    }

    fn run_set_custom_dns(
        &mut self,
        dish_id: String,
        dish_name: String,
        router_id: String,
        nameservers: Vec<String>,
    ) -> RouterConfigWriteOutcome {
        let Some(normalized) = uplook_core::router_config::normalize_nameservers(&nameservers)
        else {
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message: "Enter up to 4 valid IP addresses. Nothing was sent.".into(),
            };
        };
        if !self.dish_still_selected(&dish_id) {
            return RouterConfigWriteOutcome::DishSwitched { dish_id, dish_name };
        }
        // Hold router-write.lock from the first read to the last.
        let _lock = match self.acquire_router_settings_lock() {
            Ok(g) => g,
            Err(message) => {
                return RouterConfigWriteOutcome::Refused {
                    dish_id,
                    dish_name,
                    message,
                };
            }
        };
        if !self.dish_still_selected(&dish_id) {
            return RouterConfigWriteOutcome::DishSwitched { dish_id, dish_name };
        }
        if self.main_router.as_deref() != Ok(router_id.as_str()) {
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message:
                    "This dish's main router changed. Refresh and try again. Nothing was sent."
                        .into(),
            };
        }
        if lock(&self.overview).signed_out
            || matches!(self.account.ensure_signed_in(), Err(CloudError::SignedOut))
        {
            lock(&self.overview).signed_out = true;
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message: "Your Starlink login expired. Nothing was sent. Sign in again.".into(),
            };
        }

        // One approved read immediately before the change (to confirm router is reachable).
        if let Err(err) = self.account.router_config(&router_id) {
            if matches!(err, CloudError::SignedOut) {
                lock(&self.overview).signed_out = true;
                return RouterConfigWriteOutcome::Refused {
                    dish_id,
                    dish_name,
                    message: "Your Starlink login expired. Nothing was sent. Sign in again.".into(),
                };
            }
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message: "Could not check your router first. Nothing was sent.".into(),
            };
        }

        if !self.dish_still_selected(&dish_id) {
            return RouterConfigWriteOutcome::DishSwitched { dish_id, dish_name };
        }
        // Single narrow write (never retried).
        let write_res = self.account.set_custom_dns(&router_id, &normalized);
        let write_err = match self.classify_router_write_error(write_res) {
            Ok(w) => w,
            Err((true, msg)) => {
                return RouterConfigWriteOutcome::Unconfirmed {
                    dish_id,
                    dish_name,
                    read_back: None,
                    message: msg,
                };
            }
            Err((false, msg)) => {
                return RouterConfigWriteOutcome::Refused {
                    dish_id,
                    dish_name,
                    message: msg,
                };
            }
        };

        if !self.dish_still_selected(&dish_id) {
            let msg = match write_err {
                None => {
                    "Sent, but you switched dishes before Uplook could check the result.".into()
                }
                Some(reason) => {
                    format!("Sent ({reason}), and you switched dishes before Uplook could check.")
                }
            };
            return RouterConfigWriteOutcome::Unconfirmed {
                dish_id,
                dish_name,
                read_back: None,
                message: msg,
            };
        }

        // Single check afterward.
        let check = self.account.router_config(&router_id);
        let verified = |cfg: &RouterConfigState| {
            let actual = uplook_core::router_config::normalize_nameservers(&cfg.nameservers);
            actual.as_deref() == Some(normalized.as_slice())
        };
        let label = if normalized.is_empty() {
            "Automatic (Starlink)".to_owned()
        } else {
            normalized.join(", ")
        };
        match (write_err, check) {
            (None, Ok(raw)) => {
                let Some(cfg) = parse_router_config(&raw) else {
                    return RouterConfigWriteOutcome::Unconfirmed {
                        dish_id,
                        dish_name,
                        read_back: None,
                        message: "Uplook couldn't confirm this because your router's reply could not be read.".into(),
                    };
                };
                if verified(&cfg) {
                    RouterConfigWriteOutcome::Saved {
                        dish_id,
                        dish_name,
                        config: cfg,
                        message: format!("Saved DNS setting: {label}."),
                    }
                } else {
                    RouterConfigWriteOutcome::NoEffect {
                        dish_id,
                        dish_name,
                        config: cfg,
                        message: "Your router accepted this change, but it still shows the previous DNS setting.".into(),
                    }
                }
            }
            (_, Err(CloudError::SignedOut)) => {
                lock(&self.overview).signed_out = true;
                RouterConfigWriteOutcome::Unconfirmed {
                    dish_id,
                    dish_name,
                    read_back: None,
                    message: "Your Starlink login expired after sending this change, so it may have been applied. Sign in again to check.".into(),
                }
            }
            (None, Err(_)) => RouterConfigWriteOutcome::Unconfirmed {
                dish_id,
                dish_name,
                read_back: None,
                message: "Uplook couldn't confirm this because your router couldn't be checked afterward.".into(),
            },
            (Some(reason), Ok(raw)) => {
                let parsed = parse_router_config(&raw);
                let finding = match &parsed {
                    Some(cfg) if verified(cfg) => "Checking afterward shows the new DNS setting.",
                    Some(_) => "Checking afterward still shows the previous DNS setting.",
                    None => "Your router's reply could not be read.",
                };
                RouterConfigWriteOutcome::Unconfirmed {
                    dish_id,
                    dish_name,
                    read_back: parsed,
                    message: format!("Uplook couldn't confirm this. {reason} {finding}"),
                }
            }
            (Some(reason), Err(_)) => RouterConfigWriteOutcome::Unconfirmed {
                dish_id,
                dish_name,
                read_back: None,
                message: format!(
                    "Uplook couldn't confirm this. {reason} Checking afterward also failed."
                ),
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_update_wifi_networks(
        &mut self,
        dish_id: String,
        dish_name: String,
        router_id: String,
        opened_networks: Vec<Value>,
        mut update: Value,
        mut change: uplook_core::router_networks::NetworkChange,
        password_changed: bool,
        subnet_changed: bool,
    ) -> RouterConfigWriteOutcome {
        use uplook_core::router_networks::{
            build_networks_write, network_change_visible, summarize_networks,
        };

        let scrub_secrets =
            |upd: &mut Value, chg: &mut uplook_core::router_networks::NetworkChange| {
                scrub_wifi_secrets(upd, chg);
            };

        if !self.dish_still_selected(&dish_id) {
            scrub_secrets(&mut update, &mut change);
            return RouterConfigWriteOutcome::DishSwitched { dish_id, dish_name };
        }
        let mut lock_guard = match self.acquire_router_settings_lock() {
            Ok(g) => Some(g),
            Err(message) => {
                scrub_secrets(&mut update, &mut change);
                return RouterConfigWriteOutcome::Refused {
                    dish_id,
                    dish_name,
                    message,
                };
            }
        };
        if !self.dish_still_selected(&dish_id) {
            scrub_secrets(&mut update, &mut change);
            return RouterConfigWriteOutcome::DishSwitched { dish_id, dish_name };
        }
        if self.main_router.as_deref() != Ok(router_id.as_str()) {
            scrub_secrets(&mut update, &mut change);
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message:
                    "This dish's main router changed. Refresh and try again. Nothing was sent."
                        .into(),
            };
        }
        if lock(&self.overview).signed_out
            || matches!(self.account.ensure_signed_in(), Err(CloudError::SignedOut))
        {
            lock(&self.overview).signed_out = true;
            scrub_secrets(&mut update, &mut change);
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message: "Your Starlink login expired. Nothing was sent. Sign in again.".into(),
            };
        }

        // Pre-read current router config under lock and verify networks have not changed.
        let raw_before = match self.account.router_config(&router_id) {
            Ok(raw) => raw,
            Err(CloudError::SignedOut) => {
                lock(&self.overview).signed_out = true;
                scrub_secrets(&mut update, &mut change);
                return RouterConfigWriteOutcome::Refused {
                    dish_id,
                    dish_name,
                    message: "Your Starlink login expired. Nothing was sent. Sign in again.".into(),
                };
            }
            Err(_) => {
                scrub_secrets(&mut update, &mut change);
                return RouterConfigWriteOutcome::Refused {
                    dish_id,
                    dish_name,
                    message: "Could not check your router first. Nothing was sent.".into(),
                };
            }
        };
        let Some(before) = parse_router_config(&raw_before) else {
            scrub_secrets(&mut update, &mut change);
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message: "Your router returned settings that could not be read. Nothing was sent."
                    .into(),
            };
        };
        let Some(fresh_networks) = before.networks.clone() else {
            scrub_secrets(&mut update, &mut change);
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message: "Your router did not return its WiFi networks list. Nothing was sent."
                    .into(),
            };
        };
        if fresh_networks.is_empty() {
            scrub_secrets(&mut update, &mut change);
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message: "Your router returned an empty WiFi networks list. Nothing was sent."
                    .into(),
            };
        }
        if fresh_networks.len() != opened_networks.len()
            || summarize_networks(&fresh_networks) != summarize_networks(&opened_networks)
        {
            scrub_secrets(&mut update, &mut change);
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message: "Your router's WiFi networks changed since you opened this form. Refresh and try again. Nothing was sent.".into(),
            };
        }
        if let Err(err) = build_networks_write(&fresh_networks, &update) {
            let msg = wifi_refusal_message(err.key, &err.vars);
            scrub_secrets(&mut update, &mut change);
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message: format!("{msg} Nothing was sent."),
            };
        }

        if !self.dish_still_selected(&dish_id) {
            scrub_secrets(&mut update, &mut change);
            return RouterConfigWriteOutcome::DishSwitched { dish_id, dish_name };
        }
        // Single narrow write (never retried). Scrub passwords immediately afterward.
        let write_res = self
            .account
            .set_wifi_networks(&router_id, &fresh_networks, &update);
        scrub_secrets(&mut update, &mut change);

        let write_err = match self.classify_router_write_error(write_res) {
            Ok(w) => w,
            Err((true, msg)) => {
                if subnet_changed && let Some(folder) = self.saved_configs.folder() {
                    uplook_recorder::rules::mark_subnet_changed(folder, &dish_id);
                }
                return RouterConfigWriteOutcome::Unconfirmed {
                    dish_id,
                    dish_name,
                    read_back: None,
                    message: msg,
                };
            }
            Err((false, msg)) => {
                return RouterConfigWriteOutcome::Refused {
                    dish_id,
                    dish_name,
                    message: msg,
                };
            }
        };

        // Once sent (or reply lost), mark subnet recheck immediately if the subnet changed.
        if subnet_changed && let Some(folder) = self.saved_configs.folder() {
            uplook_recorder::rules::mark_subnet_changed(folder, &dish_id);
        }

        // Release router-write.lock while waiting 45 seconds without contacting the router.
        drop(lock_guard.take());
        for _ in 0..90 {
            if !self.dish_still_selected(&dish_id) {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }

        let mut notes = String::new();
        if password_changed {
            notes.push_str(" Note: WiFi passwords cannot be confirmed automatically.");
        }
        if subnet_changed {
            notes.push_str(
                " Devices will receive new addresses — check Network to confirm Uplook still recognizes this computer before rules can pause devices.",
            );
        }

        if !self.dish_still_selected(&dish_id) {
            let base = match write_err {
                None => {
                    "Sent, but you switched dishes before Uplook could check the result.".into()
                }
                Some(reason) => {
                    format!("Sent ({reason}), and you switched dishes before Uplook could check.")
                }
            };
            return RouterConfigWriteOutcome::Unconfirmed {
                dish_id,
                dish_name,
                read_back: None,
                message: format!("{base}{notes}"),
            };
        }

        let _lock = match self.acquire_router_settings_lock() {
            Ok(g) => g,
            Err(message) => {
                return RouterConfigWriteOutcome::Unconfirmed {
                    dish_id,
                    dish_name,
                    read_back: None,
                    message: format!(
                        "Sent, but Uplook couldn't confirm the result ({message}).{notes}"
                    ),
                };
            }
        };

        // Single check afterward.
        let check = self.account.router_config(&router_id);
        let visible = |cfg: &RouterConfigState| {
            cfg.networks
                .as_deref()
                .is_some_and(|nets| network_change_visible(&change, nets))
        };
        match (write_err, check) {
            (None, Ok(raw)) => {
                let Some(cfg) = parse_router_config(&raw) else {
                    return RouterConfigWriteOutcome::Unconfirmed {
                        dish_id,
                        dish_name,
                        read_back: None,
                        message: format!(
                            "Uplook couldn't confirm this because your router's reply could not be read.{notes}"
                        ),
                    };
                };
                if visible(&cfg) {
                    RouterConfigWriteOutcome::Saved {
                        dish_id,
                        dish_name,
                        config: cfg,
                        message: format!("Saved WiFi network settings.{notes}"),
                    }
                } else {
                    RouterConfigWriteOutcome::NoEffect {
                        dish_id,
                        dish_name,
                        config: cfg,
                        message: format!(
                            "Your router accepted this change, but it does not show the new WiFi settings yet.{notes}"
                        ),
                    }
                }
            }
            (_, Err(CloudError::SignedOut)) => {
                lock(&self.overview).signed_out = true;
                RouterConfigWriteOutcome::Unconfirmed {
                    dish_id,
                    dish_name,
                    read_back: None,
                    message: format!(
                        "Your Starlink login expired after sending this change, so it may have been applied. Sign in again to check.{notes}"
                    ),
                }
            }
            (None, Err(_)) => RouterConfigWriteOutcome::Unconfirmed {
                dish_id,
                dish_name,
                read_back: None,
                message: format!(
                    "Uplook couldn't confirm this because your router couldn't be checked after restarting.{notes}"
                ),
            },
            (Some(reason), Ok(raw)) => {
                let parsed = parse_router_config(&raw);
                let finding = match &parsed {
                    Some(cfg) if visible(cfg) => {
                        "Checking afterward shows the new WiFi network settings."
                    }
                    Some(_) => {
                        "Checking afterward does not show the new WiFi network settings yet."
                    }
                    None => "Your router's reply could not be read.",
                };
                RouterConfigWriteOutcome::Unconfirmed {
                    dish_id,
                    dish_name,
                    read_back: parsed,
                    message: format!("Uplook couldn't confirm this. {reason} {finding}{notes}"),
                }
            }
            (Some(reason), Err(_)) => RouterConfigWriteOutcome::Unconfirmed {
                dish_id,
                dish_name,
                read_back: None,
                message: format!(
                    "Uplook couldn't confirm this. {reason} Checking afterward also failed.{notes}"
                ),
            },
        }
    }

    fn run_set_bypass_mode(
        &mut self,
        dish_id: String,
        dish_name: String,
        router_id: String,
        enabled: bool,
    ) -> RouterConfigWriteOutcome {
        if !self.dish_still_selected(&dish_id) {
            return RouterConfigWriteOutcome::DishSwitched { dish_id, dish_name };
        }
        let mut lock_guard = match self.acquire_router_settings_lock() {
            Ok(g) => Some(g),
            Err(message) => {
                return RouterConfigWriteOutcome::Refused {
                    dish_id,
                    dish_name,
                    message,
                };
            }
        };
        if !self.dish_still_selected(&dish_id) {
            return RouterConfigWriteOutcome::DishSwitched { dish_id, dish_name };
        }
        let expected_router = if enabled {
            self.main_router.as_deref() == Ok(router_id.as_str())
        } else {
            self.main_router.as_deref() == Ok(router_id.as_str())
                || lock(&self.overview).bypassed_router.as_deref() == Some(router_id.as_str())
        };
        if !expected_router {
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message: "This router does not match the selected dish. Nothing was sent.".into(),
            };
        }
        if lock(&self.overview).signed_out
            || matches!(self.account.ensure_signed_in(), Err(CloudError::SignedOut))
        {
            lock(&self.overview).signed_out = true;
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message: "Your Starlink login expired. Nothing was sent. Sign in again.".into(),
            };
        }

        // One approved read immediately before the change.
        if let Err(err) = self.account.router_config(&router_id) {
            if matches!(err, CloudError::SignedOut) {
                lock(&self.overview).signed_out = true;
                return RouterConfigWriteOutcome::Refused {
                    dish_id,
                    dish_name,
                    message: "Your Starlink login expired. Nothing was sent. Sign in again.".into(),
                };
            }
            let message = if enabled {
                "Could not check your router first. Nothing was sent."
            } else {
                "Could not reach your router through your account. You may need another internet connection or a factory reset of the router. Nothing was sent."
            };
            return RouterConfigWriteOutcome::Refused {
                dish_id,
                dish_name,
                message: message.into(),
            };
        }

        if !self.dish_still_selected(&dish_id) {
            return RouterConfigWriteOutcome::DishSwitched { dish_id, dish_name };
        }
        // Single narrow write (never retried).
        let write_res = self.account.set_bypass_mode(&router_id, enabled);
        let write_err = match self.classify_router_write_error(write_res) {
            Ok(w) => w,
            Err((true, msg)) => {
                return RouterConfigWriteOutcome::Unconfirmed {
                    dish_id,
                    dish_name,
                    read_back: None,
                    message: msg,
                };
            }
            Err((false, msg)) => {
                return RouterConfigWriteOutcome::Refused {
                    dish_id,
                    dish_name,
                    message: msg,
                };
            }
        };

        // If the reply was lost/timed out, release the lock while waiting briefly for restart.
        if write_err.is_some() {
            drop(lock_guard.take());
            for _ in 0..30 {
                if !self.dish_still_selected(&dish_id) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }

        if !self.dish_still_selected(&dish_id) {
            let msg = match write_err {
                None => {
                    "Sent, but you switched dishes before Uplook could check the result.".into()
                }
                Some(reason) => {
                    format!("Sent ({reason}), and you switched dishes before Uplook could check.")
                }
            };
            return RouterConfigWriteOutcome::Unconfirmed {
                dish_id,
                dish_name,
                read_back: None,
                message: msg,
            };
        }

        let _lock_after = match lock_guard {
            Some(g) => g,
            None => match self.acquire_router_settings_lock() {
                Ok(g) => g,
                Err(message) => {
                    return RouterConfigWriteOutcome::Unconfirmed {
                        dish_id,
                        dish_name,
                        read_back: None,
                        message: format!(
                            "Sent, but Uplook couldn't confirm the result ({message})."
                        ),
                    };
                }
            },
        };

        let check = self.account.router_config(&router_id);
        let label = if enabled { "On" } else { "Off" };
        match (write_err, check) {
            (None, Ok(raw)) => {
                let Some(cfg) = parse_router_config(&raw) else {
                    return RouterConfigWriteOutcome::Unconfirmed {
                        dish_id,
                        dish_name,
                        read_back: None,
                        message: "Uplook couldn't confirm this because your router's reply could not be read.".into(),
                    };
                };
                if cfg.bypass_mode == enabled {
                    RouterConfigWriteOutcome::Saved {
                        dish_id,
                        dish_name,
                        config: cfg,
                        message: format!("Bypass mode is now {label}."),
                    }
                } else {
                    let current_label = if cfg.bypass_mode { "On" } else { "Off" };
                    RouterConfigWriteOutcome::NoEffect {
                        dish_id,
                        dish_name,
                        config: cfg,
                        message: format!(
                            "Your router accepted this change, but bypass mode still reports {current_label}."
                        ),
                    }
                }
            }
            (_, Err(CloudError::SignedOut)) => {
                lock(&self.overview).signed_out = true;
                RouterConfigWriteOutcome::Unconfirmed {
                    dish_id,
                    dish_name,
                    read_back: None,
                    message: "Your Starlink login expired after sending this change, so it may have been applied. Sign in again to check.".into(),
                }
            }
            (None, Err(_)) => RouterConfigWriteOutcome::Unconfirmed {
                dish_id,
                dish_name,
                read_back: None,
                message: "Uplook couldn't confirm this because your router couldn't be checked afterward.".into(),
            },
            (Some(reason), Ok(raw)) => {
                let parsed = parse_router_config(&raw);
                let finding = match &parsed {
                    Some(cfg) if cfg.bypass_mode == enabled => {
                        format!("Checking afterward shows bypass mode is {label}.")
                    }
                    Some(cfg) => format!(
                        "Checking afterward shows bypass mode is {}.",
                        if cfg.bypass_mode { "On" } else { "Off" }
                    ),
                    None => "Your router's reply could not be read.".to_owned(),
                };
                RouterConfigWriteOutcome::Unconfirmed {
                    dish_id,
                    dish_name,
                    read_back: parsed,
                    message: format!("Uplook couldn't confirm this. {reason} {finding}"),
                }
            }
            (Some(reason), Err(_)) => RouterConfigWriteOutcome::Unconfirmed {
                dish_id,
                dish_name,
                read_back: None,
                message: format!(
                    "Uplook couldn't confirm this. {reason} Checking afterward also failed."
                ),
            },
        }
    }

    /// Delegate to the shared cross-process router write flow (locked with `router-write.lock`).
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
        wake: &dyn Fn(),
    ) -> DeviceWriteOutcome {
        struct AppWriteHooks<'a> {
            overview: &'a Mutex<Overview>,
            showing: Option<&'a str>,
            main_router: Result<&'a str, &'a str>,
            dish_id: &'a str,
            router_id: &'a str,
            live_clients: &'a [Value],
            client_id: u64,
            live: &'a Value,
            safety: &'a PauseSafety,
            wake: &'a dyn Fn(),
        }

        impl WriteHooks for AppWriteHooks<'_> {
            fn still_valid(&self) -> Result<(), String> {
                let (offline, switch_requested) = {
                    let ov = lock(self.overview);
                    (
                        ov.dish_unreachable || ov.dish_quiet || ov.internet_unreachable,
                        ov.requested_dish_id
                            .as_deref()
                            .is_some_and(|req| req != self.dish_id),
                    )
                };
                if offline {
                    return Err(
                        "Can't make this change right now — your dish isn't reachable. Nothing was saved to send later."
                            .into(),
                    );
                }
                if self.showing != Some(self.dish_id) || switch_requested {
                    return Err("Cancelled because you switched dishes.".into());
                }
                if self.main_router != Ok(self.router_id) {
                    return Err(self
                        .main_router
                        .err()
                        .unwrap_or("This dish's main router changed.")
                        .into());
                }
                Ok(())
            }

            fn check_host(&self, config_entry: Option<&Value>) -> Result<(), String> {
                let fresh_host = crate::device_prefs::detect_host_identity();
                let all_protected = crate::device_prefs::host_key_set(
                    self.live_clients,
                    &fresh_host,
                    self.safety.chosen_host.as_deref(),
                    &self.safety.joined,
                );
                let any_detected_is_host = self.live_clients.iter().any(|c| {
                    let k = usage_key(c["clientId"].as_u64(), c["macAddress"].as_str());
                    all_protected.contains(&k) || self.safety.protected_keys.contains(&k)
                });
                let host_known = self.safety.chosen_host.is_some() || any_detected_is_host;
                let target_key = usage_key(Some(self.client_id), self.live["macAddress"].as_str());
                let is_self = self.safety.protected_keys.contains(&target_key)
                    || all_protected.contains(&target_key)
                    || client_matches_host(self.live, &fresh_host)
                    || config_entry.is_some_and(|c| client_matches_host(c, &fresh_host));
                if is_self {
                    return Err(format!(
                        "Refused to pause {} — pausing yourself would disconnect Uplook.",
                        crate::device_prefs::HOST_LONG_LABEL
                    ));
                }
                if !host_known {
                    return Err(format!(
                        "Refused to pause — Uplook doesn't know which connected device is {}. Pick it on Network first.",
                        crate::device_prefs::HOST_THIS_LOWER
                    ));
                }
                Ok(())
            }

            fn on_waiting_lock(&mut self, waiting: bool) {
                lock(self.overview).write_waiting_lock = waiting;
                (self.wake)();
            }

            fn on_signed_out(&mut self) {
                lock(self.overview).signed_out = true;
            }
        }

        let lock_folder = self.saved_configs.folder().map(PathBuf::from);
        let req = DeviceWriteRequest {
            dish_id,
            router_id,
            client_id,
            paused,
            new_name,
            live,
            live_clients: &self.router.clients,
            allow_missing: safety.allow_missing,
            lock_folder: lock_folder.as_deref(),
            lock_timeout: LOCK_TIMEOUT,
        };
        let mut hooks = AppWriteHooks {
            overview: &self.overview,
            showing: self.showing.as_deref(),
            main_router: self.main_router.as_deref().map_err(|e| *e),
            dish_id,
            router_id,
            live_clients: &self.router.clients,
            client_id,
            live,
            safety,
            wake,
        };
        let outcome =
            execute_device_write(&mut self.account, &mut self.saved_configs, &req, &mut hooks);
        if matches!(
            outcome,
            DeviceWriteOutcome::Confirmed { .. } | DeviceWriteOutcome::ConfirmedWithWarning { .. }
        ) {
            if let Some(client) = self
                .router
                .clients
                .iter_mut()
                .find(|c| c["clientId"].as_u64() == Some(client_id))
            {
                if let Some(want_paused) = paused {
                    client["blocked"] = Value::Bool(want_paused);
                }
                if let Some(want_name) = new_name.map(str::trim) {
                    client["givenName"] = Value::String(want_name.to_owned());
                }
            }
            lock(&self.overview).router = Arc::new(self.router.clone());
            if let (Some(want_paused), Some(dir)) = (paused, lock_folder.as_deref()) {
                let ck = usage_key(Some(client_id), live["macAddress"].as_str());
                let lbl = crate::devices::name(live);
                let _ = uplook_recorder::rules::note_manual_pause(
                    dir,
                    dish_id,
                    &ck,
                    Some(client_id),
                    lbl,
                    live["macAddress"].as_str(),
                    want_paused,
                    now_ms(),
                );
            }
        }
        outcome
    }

    fn run_start_speed_test(
        &mut self,
        dish_id: String,
        router_id: String,
        run_id: u64,
        reply: &Sender<SpeedTestReply>,
        wake: &dyn Fn(),
    ) {
        let outcome = if !self.dish_still_selected(&dish_id) {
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
        let outcome = if !self.dish_still_selected(&dish_id)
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
        let switch_pending = lock(&self.overview)
            .requested_dish_id
            .as_deref()
            .is_some_and(|req| Some(req) != self.showing.as_deref());
        if asked.timed
            && !switch_pending
            && !due(self.status_read, STATUS_EVERY)
            && let Some(id) = self.showing.clone()
        {
            if self.aiming.load(Ordering::Relaxed) {
                self.read_status(&id)?;
            }
            return self.read_history(&id);
        }
        // The list can come back in another order, so hold on to the dish itself, and keep
        // the dishes in the same places on screen.
        let wanted = asked.dish.as_ref();
        let mut dishes = self.account.devices()?;
        dishes.retain(|device| device.kind == DeviceKind::Dish);
        dishes.sort_by(|a, b| a.id.cmp(&b.id));
        self.dishes = dishes;
        let place = |id: Option<&String>| self.dishes.iter().position(|d| Some(&d.id) == id);
        let newest = || {
            let dishes = self.dishes.iter().enumerate();
            dishes.max_by(|a, b| a.1.reported_ms.total_cmp(&b.1.reported_ms))
        };
        let chosen = place(wanted)
            .or_else(|| place(self.showing.as_ref()))
            .or_else(|| newest().map(|(at, _)| at))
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
            overview.status_ms = None;
            overview.status_failed = false;
            overview.map_read = MapRead::Idle;
            overview.dish = Some(dish.id.clone());
            overview.past_events = Arc::default();
            overview.skies = Arc::default();
            overview.main_router = Err("Your dish has not named its router yet.".into());
            overview.bypassed_router = None;
            overview.router = Arc::default();
            overview.plan = self.plan_of(&dish.id);
            overview.h3_cell_id = dish.get("H3CellId").cloned();
            overview.dish_offline_streak = 0;
            overview.internet_down_streak = 0;
            overview.dish_unreachable = false;
            overview.dish_quiet = dish_is_quiet(dish.reported_ms, now_ms());
            overview.internet_unreachable = false;
            overview.error = None;
            overview.error_detail = None;
            overview.failures = 0;
        }
        {
            let of = |column: &str| dish.get(column).and_then(number);
            let mut overview = lock(&self.overview);
            overview.reported_ms = self.dishes.iter().map(|dish| dish.reported_ms).collect();
            overview.dish_ids = self.dishes.iter().map(|dish| dish.id.clone()).collect();
            overview.dish_names = self
                .dishes
                .iter()
                .map(|d| self.dish_name_of(&d.id))
                .collect();
            overview.glances = Arc::new(self.glances());
            overview.chosen = chosen;
            if overview.requested_dish_id.as_deref() == Some(dish.id.as_str())
                || (asked.dish.is_some()
                    && !self
                        .dishes
                        .iter()
                        .any(|d| Some(&d.id) == overview.requested_dish_id.as_ref()))
            {
                overview.requested_dish_id = None;
            }
            overview.dish_quiet = dish_is_quiet(dish.reported_ms, now_ms());
            overview.uptime_s = of("Uptime");
            overview.signal_quality = of("SignalQuality");
            overview.h3_cell_id = dish.get("H3CellId").cloned();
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
            overview.glances = Arc::new(self.glances());
            drop(overview);
            self.warn_of_limits();
        }
        asked_dish
    }

    /// From the list that was read anyway, so that nothing more is asked of any dish.
    fn glances(&self) -> Vec<Glance> {
        let now = now_ms();
        let of = |(at, dish): (usize, &Device)| {
            let read = |column: &str| dish.get(column).and_then(number);
            Glance {
                id: dish.id.clone(),
                name: self
                    .dish_name_of(&dish.id)
                    .unwrap_or_else(|| format!("Dish {}", at + 1)),
                reported_ms: dish.reported_ms,
                is_quiet: dish_is_quiet(dish.reported_ms, now),
                down_mbps: read("DownlinkThroughput"),
                up_mbps: read("UplinkThroughput"),
                latency_ms: read("PingLatencyMsAvg"),
                ping_loss: read("PingDropRateAvg"),
                obstructed_pct: read("ObstructionPercentTime"),
                signal: read("SignalQuality"),
                uptime_s: read("Uptime"),
                alerts: dish
                    .get("ActiveAlerts")
                    .and_then(Value::as_array)
                    .map(Vec::len),
            }
        };
        self.dishes.iter().enumerate().map(of).collect()
    }

    /// Once a cycle for each plan that will not last it. Noted even with notifications off,
    /// so that turning them on brings no old news.
    fn warn_of_limits(&self) {
        let Some(store) = &self.store else { return };
        for line in &self.lines {
            let Some(ahead) = cycle_forecast(&line.usage) else {
                continue;
            };
            let (Some(warning), Some(number)) =
                (ahead.warning(), line.plan["serviceLineNumber"].as_str())
            else {
                continue;
            };
            let key = format!("data-limit:{number}:{}", ahead.key());
            if store.claim_notice(&key, now_ms()).unwrap_or(false) {
                notify::rule_notice("Starlink data", &format!("{warning}."));
            }
        }
    }

    fn plan_of(&self, dish: &str) -> Option<Arc<ServiceLine>> {
        let theirs = self.lines.iter().find(|line| line.serves(dish));
        let only = self.lines.first().filter(|_| self.lines.len() == 1);
        theirs.or(only).cloned()
    }

    fn dish_name_of(&self, dish: &str) -> Option<String> {
        self.plan_of(dish).and_then(|line| line.dish_name(dish))
    }

    fn read_history(&mut self, id: &str) -> Result<(), CloudError> {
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
        self.live.record(&mut self.held, &history, None);
        lock(&self.overview).loaded_ms = Some(now_ms());
        Ok(())
    }

    fn read_status(&mut self, id: &str) -> Result<Value, CloudError> {
        let status = self.account.read(id, Read::DishStatus);
        if let Ok(status) = &status {
            if let Some(store) = &self.store {
                let now = now_ms();
                let _ = store.note_aim(id, status, now);
                if let Some(version) = status["deviceInfo"]["softwareVersion"].as_str() {
                    let _ = store.note_firmware(id, "dish", version, now);
                }
            }
            self.live.read().status = status.clone();
        }
        let mut overview = lock(&self.overview);
        overview.status_failed = status.is_err();
        if status.is_ok() {
            overview.status_ms = Some(now_ms());
        }
        status
    }

    fn ask_dish(&mut self, id: &str, wake: &dyn Fn()) -> Result<(), CloudError> {
        let status = self.read_status(id)?;
        // Now, while the times it gives its routers are fresh.
        self.main_router = main_router(&status);
        let bypassed = bypassed_router(&status);
        let mut overview = lock(&self.overview);
        overview.main_router = self.main_router.clone().map_err(str::to_owned);
        overview.bypassed_router = bypassed;
        drop(overview);
        self.read_history(id)?;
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
            let now = now_ms();
            self.router.status_read_ms = Some(now);
            if let (Some(store), Some(dish), Some(version)) = (
                &self.store,
                &self.showing,
                self.router.status["deviceInfo"]["softwareVersion"].as_str(),
            ) {
                let _ = store.note_firmware(dish, "router", version, now);
            }
            // Some firmware refuses this one through the account. The rest still counts.
            if self.router.radios_problem.is_none() {
                match self.account.read(id, Read::RouterRadios) {
                    Ok(radios) => self.router.radios = radios,
                    // 7 is refused and 12 is unsupported. Any other trouble may pass.
                    Err(CloudError::Device(error))
                        if error.grpc_status != 7.0 && error.grpc_status != 12.0 => {}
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

pub fn verify_dish_change(change: &DishConfigChange, actual: &DishConfigState) -> bool {
    match change {
        DishConfigChange::SnowMelt(mode) => actual.snow_melt() == *mode,
        DishConfigChange::SleepSchedule {
            enabled,
            start_utc_minutes,
            duration_minutes,
        } => {
            enabled.is_none_or(|e| actual.power_save_mode == e)
                && start_utc_minutes.is_none_or(|s| actual.power_save_start_minutes == s)
                && duration_minutes.is_none_or(|d| actual.power_save_duration_minutes == d)
        }
        DishConfigChange::UpdateWindow(hour) => actual.swupdate_reboot_hour == *hour,
        DishConfigChange::UpdateDeferral(enabled) => {
            actual.swupdate_three_day_deferral_enabled == *enabled
        }
    }
}

fn mesh_auth_label(val: &Value) -> &'static str {
    match val {
        Value::String(s) => match s.as_str() {
            "MESH_AUTH_TRUSTED" => "Trusted",
            "MESH_AUTH_NEW" => "New (not yet trusted)",
            "MESH_AUTH_UNTRUSTED" => "Not trusted",
            _ => "Unknown",
        },
        Value::Number(n) => match n.as_u64() {
            Some(2) => "Trusted",
            Some(1) => "New (not yet trusted)",
            Some(3) => "Not trusted",
            _ => "Unknown",
        },
        _ => "Unknown",
    }
}

/// Parse a `wifiGetConfig` reply (`wifiConfig` object). Returns `None` if not an object.
/// On a successful read, omitted `nameservers` means empty (Automatic / Starlink DNS),
/// while omitted `meshConfigs` stays `None` because a missing list is not proof it is empty.
pub fn parse_router_config(raw: &Value) -> Option<RouterConfigState> {
    let obj = raw.as_object()?;
    let country_code = obj
        .get("countryCode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let nameservers = obj
        .get("nameservers")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mesh_configs = obj.get("meshConfigs").and_then(Value::as_object).cloned();
    let mut mesh_nodes = Vec::new();
    if let Some(ref map) = mesh_configs {
        for (id, node) in map {
            let display_name = node["displayName"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Unnamed mesh node")
                .to_owned();
            let auth_label = mesh_auth_label(&node["auth"]).to_owned();
            mesh_nodes.push(MeshNodeInfo {
                id: id.clone(),
                display_name,
                auth_label,
            });
        }
        mesh_nodes.sort_by(|a, b| a.display_name.cmp(&b.display_name).then(a.id.cmp(&b.id)));
    }
    let networks = obj.get("networks").and_then(Value::as_array).cloned();
    let bypass_mode = obj
        .get("bypassMode")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(RouterConfigState {
        country_code,
        nameservers,
        mesh_configs,
        mesh_nodes,
        networks,
        bypass_mode,
    })
}

/// Plain-English message for error keys returned by `uplook_core::router_networks`.
pub fn wifi_refusal_message(key: &str, vars: &[(&str, String)]) -> String {
    match key {
        "errors.networkNameEmpty" => "Enter a WiFi network name.".into(),
        "errors.networkNameTooLong" => "WiFi network names must be 32 characters or fewer.".into(),
        "errors.networkSplitNameSame" => {
            "The separate 2.4 GHz name must be different from the main network name.".into()
        }
        "errors.networkPasswordLength" => {
            "WiFi passwords must be between 8 and 63 characters.".into()
        }
        "errors.networkPasswordCharacters" => {
            "New WiFi passwords can contain only standard printable characters.".into()
        }
        "errors.networkPasswordMasked" => {
            "Replace masked dots with the real password — dots cannot be saved.".into()
        }
        "errors.networkPasswordMissing" => {
            let ssid = vars
                .iter()
                .find(|(k, _)| *k == "ssid")
                .map(|(_, v)| v.as_str())
                .unwrap_or("each network");
            format!("Enter the current password for \"{ssid}\".")
        }
        "errors.networkSubnetUnsupported" => "Choose one of the supported subnets.".into(),
        "errors.networkSubnetTaken" => "Another WiFi network already uses that subnet.".into(),
        "errors.networkNoFreeSubnet" => "No free subnet is available for a new network.".into(),
        "errors.networkMainRemoval" => "The main WiFi network cannot be removed.".into(),
        "errors.networkNameTaken" => "Another WiFi network already uses that name.".into(),
        "errors.networkNotEditable" => {
            "This network uses settings Uplook cannot safely edit.".into()
        }
        "errors.networkNeedsDefault" => "At least one ordinary WiFi network must remain.".into(),
        "errors.networksUnrecognized" => {
            "Uplook does not recognize one or more networks on this router.".into()
        }
        "errors.networksChanged" => {
            "Your router's WiFi networks changed since you opened this form. Refresh and try again."
                .into()
        }
        "errors.routerNoNetworks" => "Your router did not return any WiFi networks.".into(),
        _ => "Check your WiFi network settings and try again.".into(),
    }
}

/// Compare every mesh node except `target_id` between `before` and `after`, ignoring
/// `incarnation` (which the router increments itself). Returns `(missing, changed)` labels.
fn diff_other_mesh_nodes(
    before: &serde_json::Map<String, Value>,
    after: &serde_json::Map<String, Value>,
    target_id: &str,
) -> (Vec<String>, Vec<String>) {
    let strip_incarnation = |v: &Value| {
        let mut c = v.clone();
        if let Some(obj) = c.as_object_mut() {
            obj.remove("incarnation");
        }
        c
    };
    let node_label = |id: &str, v: &Value| {
        v["displayName"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Unnamed mesh node ({id})"))
    };
    let mut missing = Vec::new();
    let mut changed = Vec::new();
    for (id, prev) in before {
        if id == target_id {
            continue;
        }
        let label = node_label(id, prev);
        match after.get(id) {
            None => missing.push(label),
            Some(cur) if strip_incarnation(prev) != strip_incarnation(cur) => changed.push(label),
            Some(_) => {}
        }
    }
    missing.sort();
    changed.sort();
    (missing, changed)
}
