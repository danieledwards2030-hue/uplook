//! Shared router write flow and cross-process lock, used by both the desktop app
//! and the background recorder so only one write runs at a time and every write
//! follows the same pre-read -> check -> single write -> single read-back sequence.

use crate::{Account, CloudError, MAX_DEVICE_NAME_CHARS, router_config_is_complete};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const LOCK_FILE: &str = "router-write.lock";
pub const SAVED_CONFIGS_FILE: &str = "router-configs.json";
pub const EMPTY_OK_FILE: &str = "router-empty-ok.json";
/// How long the app waits for another process's router write lock before giving up.
pub const LOCK_TIMEOUT: Duration = Duration::from_secs(30);
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Path to the shared router write lock file inside `folder`.
pub fn lock_path(folder: &Path) -> PathBuf {
    folder.join(LOCK_FILE)
}

/// Held OS advisory file lock guarding router writes. Dropping releases it; if the
/// owning process crashes, the OS releases the lock immediately.
pub struct RouterWriteGuard(#[allow(dead_code)] File);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockError {
    TimedOut,
    Io(String),
}

impl std::fmt::Display for LockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TimedOut => write!(f, "timed out waiting for the router write lock"),
            Self::Io(why) => write!(f, "could not open the router write lock: {why}"),
        }
    }
}
impl std::error::Error for LockError {}

fn open_lock_file(folder: &Path) -> Result<File, std::io::Error> {
    fs::create_dir_all(folder)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(folder, fs::Permissions::from_mode(0o700));
    }
    let path = lock_path(folder);
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
    }
    Ok(file)
}

/// Try to acquire the shared router write lock without blocking.
pub fn try_acquire_router_lock(folder: &Path) -> Result<Option<RouterWriteGuard>, LockError> {
    let file = open_lock_file(folder).map_err(|e| LockError::Io(e.to_string()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(RouterWriteGuard(file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => Err(LockError::Io(err.to_string())),
    }
}

/// Acquire the shared router write lock, polling until `timeout` elapses.
/// Calls `on_waiting(true)` as soon as contention is detected and `on_waiting(false)`
/// once the lock is acquired or waiting stops.
pub fn acquire_router_lock(
    folder: &Path,
    timeout: Duration,
    mut on_waiting: impl FnMut(bool),
) -> Result<RouterWriteGuard, LockError> {
    let file = open_lock_file(folder).map_err(|e| LockError::Io(e.to_string()))?;
    match file.try_lock() {
        Ok(()) => return Ok(RouterWriteGuard(file)),
        Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(err)) => return Err(LockError::Io(err.to_string())),
    }

    on_waiting(true);
    let deadline = Instant::now() + timeout;
    loop {
        let now = Instant::now();
        if now >= deadline {
            on_waiting(false);
            return Err(LockError::TimedOut);
        }
        let sleep_for = (deadline - now).min(LOCK_POLL_INTERVAL);
        std::thread::sleep(sleep_for);
        match file.try_lock() {
            Ok(()) => {
                on_waiting(false);
                return Ok(RouterWriteGuard(file));
            }
            Err(TryLockError::WouldBlock) => continue,
            Err(TryLockError::Error(err)) => {
                on_waiting(false);
                return Err(LockError::Io(err.to_string()));
            }
        }
    }
}

/// Atomically write JSON to `dir/name` with user-only permissions (`0600` on Unix).
pub fn write_private_json<T: Serialize>(dir: &Path, name: &str, value: &T) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    let bytes = serde_json::to_vec(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let target = dir.join(name);
    let partial = dir.join(format!("{name}.{}.{seq}.new", std::process::id()));
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let res = (|| -> std::io::Result<()> {
        let mut file = options.open(&partial)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&partial, &target)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&partial);
    }
    res
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct EmptyOkState {
    #[serde(default)]
    confirmed: HashSet<String>,
    /// Client IDs whose `clientConfigs` entry was created solely by Uplook's own pause.
    #[serde(default)]
    only_uplook_pauses: HashMap<String, HashSet<u64>>,
}

fn load_empty_ok_state(folder: Option<&Path>) -> EmptyOkState {
    let Some(text) = folder.and_then(|dir| fs::read_to_string(dir.join(EMPTY_OK_FILE)).ok()) else {
        return EmptyOkState::default();
    };
    if let Ok(state) = serde_json::from_str::<EmptyOkState>(&text) {
        return state;
    }
    // Backward compatibility with legacy plain HashSet<String> JSON array.
    let confirmed = serde_json::from_str::<HashSet<String>>(&text).unwrap_or_default();
    EmptyOkState {
        confirmed,
        only_uplook_pauses: HashMap::new(),
    }
}

fn is_only_uplook_pause_entry(entry: &Value, uplook_cids: &HashSet<u64>) -> bool {
    let Some(cid) = entry["clientId"].as_u64() else {
        return false;
    };
    if !uplook_cids.contains(&cid) {
        return false;
    }
    let has_name = entry["givenName"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty());
    if has_name {
        return false;
    }
    match entry["weeklyBlockSchedules"].as_array() {
        Some(scheds) => scheds.iter().all(|s| s["groupId"] == "_permanent"),
        None => true,
    }
}

/// Per-router last complete `clientConfigs` list, stored on disk with user-only permissions
/// (`0600` on Unix) so missing/shortened lists are caught even across restarts and for
/// disconnected devices. Never print or log its contents.
#[derive(Debug, Default)]
pub struct SavedRouterConfigs {
    folder: Option<PathBuf>,
    routers: HashMap<String, Vec<Value>>,
    /// Router IDs where the user confirmed no external device settings exist, plus
    /// client IDs paused solely by Uplook so releasing them doesn't re-ask.
    empty_ok: EmptyOkState,
    /// The file is there but can't be read, so a shortened list could not be noticed.
    unreadable: bool,
}

pub const LIST_UNREADABLE: &str = "Uplook can't read its saved copy of this router's device list, so it can't tell whether any names or schedules are missing. Nothing was changed.";
pub const MESH_LIST_UNREADABLE: &str = "Uplook can't read its saved copy of your mesh node list, so it can't tell whether any are missing. Sending anyway may remove them from the mesh.";

/// `None` when the file is there but can't be read or understood.
fn read_saved<T: serde::de::DeserializeOwned + Default>(dir: &Path, name: &str) -> Option<T> {
    match fs::read_to_string(dir.join(name)) {
        Ok(text) => serde_json::from_str(&text).ok(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(T::default()),
        Err(_) => None,
    }
}

/// Moves a damaged file out of the way without deleting it.
pub fn set_aside(dir: &Path, name: &str) -> std::io::Result<()> {
    fs::rename(dir.join(name), dir.join(format!("{name}.unreadable")))
}

impl SavedRouterConfigs {
    pub fn load(folder: Option<PathBuf>) -> Self {
        let mut saved = Self {
            folder,
            ..Self::default()
        };
        saved.reload();
        saved
    }

    pub fn is_unreadable(&self) -> bool {
        self.unreadable
    }

    /// The user chose to go on without it.
    fn start_over(&mut self) -> std::io::Result<()> {
        if let Some(dir) = self.folder.as_deref() {
            set_aside(dir, SAVED_CONFIGS_FILE)?;
        }
        self.unreadable = false;
        Ok(())
    }

    pub fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }

    /// Re-read the saved list from disk (used after acquiring the shared lock so the
    /// latest list written by another process is visible).
    pub fn reload(&mut self) {
        let folder = self.folder.clone();
        with_configs_lock(folder.as_deref(), || self.reload_unlocked());
    }

    fn reload_unlocked(&mut self) {
        let Some(dir) = self.folder.as_deref() else {
            return;
        };
        let read = read_saved(dir, SAVED_CONFIGS_FILE);
        self.unreadable = read.is_none();
        if let Some(routers) = read {
            self.routers = routers;
        }
        self.empty_ok = load_empty_ok_state(Some(dir));
    }

    pub fn get(&self, router_id: &str) -> &[Value] {
        self.routers.get(router_id).map_or(&[], Vec::as_slice)
    }

    pub fn is_empty_confirmed(&self, router_id: &str) -> bool {
        self.empty_ok.confirmed.contains(router_id)
    }

    pub fn confirm_empty(&mut self, router_id: &str) {
        let folder = self.folder.clone();
        with_configs_lock(folder.as_deref(), || {
            self.reload_unlocked();
            let changed = self.empty_ok.confirmed.insert(router_id.to_owned());
            self.empty_ok
                .only_uplook_pauses
                .entry(router_id.to_owned())
                .or_default();
            if changed {
                self.save_empty_confirmed();
            }
        });
    }

    pub fn clear_empty_confirmed(&mut self, router_id: &str) {
        let folder = self.folder.clone();
        with_configs_lock(folder.as_deref(), || {
            self.reload_unlocked();
            self.clear_empty_confirmed_unlocked(router_id);
        });
    }

    fn clear_empty_confirmed_unlocked(&mut self, router_id: &str) {
        let a = self.empty_ok.confirmed.remove(router_id);
        let b = self.empty_ok.only_uplook_pauses.remove(router_id).is_some();
        if a || b {
            self.save_empty_confirmed();
        }
    }

    /// Remember that Uplook itself paused `client_id` while this router had no external settings.
    pub fn record_uplook_pause(&mut self, router_id: &str, client_id: u64) {
        let folder = self.folder.clone();
        with_configs_lock(folder.as_deref(), || {
            self.reload_unlocked();
            if !self.is_empty_confirmed(router_id) {
                return;
            }
            if self
                .empty_ok
                .only_uplook_pauses
                .entry(router_id.to_owned())
                .or_default()
                .insert(client_id)
            {
                self.save_empty_confirmed();
            }
        });
    }

    pub fn remove_uplook_pause(&mut self, router_id: &str, client_id: u64) {
        let folder = self.folder.clone();
        with_configs_lock(folder.as_deref(), || {
            self.reload_unlocked();
            let mut changed_empty = false;
            if let Some(set) = self.empty_ok.only_uplook_pauses.get_mut(router_id) {
                changed_empty = set.remove(&client_id);
            }
            if changed_empty {
                self.save_empty_confirmed();
                if self.is_empty_confirmed(router_id)
                    && let Some(entries) = self.routers.get_mut(router_id)
                {
                    let mut single = HashSet::new();
                    single.insert(client_id);
                    let before_len = entries.len();
                    entries.retain(|e| !is_only_uplook_pause_entry(e, &single));
                    if entries.len() != before_len {
                        if entries.is_empty() {
                            self.routers.remove(router_id);
                        }
                        self.save();
                    }
                }
            }
        });
    }

    /// Keep `confirmed` only if every entry carrying settings is one of Uplook's own pauses.
    /// As soon as any external custom name, schedule, or non-Uplook pause appears, clear it.
    pub fn reconcile_empty_confirmed(&mut self, router_id: &str, entries: &[Value]) {
        let folder = self.folder.clone();
        with_configs_lock(folder.as_deref(), || {
            self.reload_unlocked();
            self.reconcile_empty_confirmed_unlocked(router_id, entries);
        });
    }

    fn reconcile_empty_confirmed_unlocked(&mut self, router_id: &str, entries: &[Value]) {
        if !self.is_empty_confirmed(router_id) {
            return;
        }
        let uplook_cids = self.empty_ok.only_uplook_pauses.get(router_id);
        let only_ours = entries
            .iter()
            .filter(|e| entry_has_settings(e))
            .all(|e| uplook_cids.is_some_and(|set| is_only_uplook_pause_entry(e, set)));
        if !only_ours {
            self.clear_empty_confirmed_unlocked(router_id);
        }
    }

    /// Returns true when the router was confirmed to have no external device settings,
    /// `wifiGetConfig` succeeded with its non-list fields present, `clientConfigs` is
    /// absent or empty, nothing besides Uplook's own pause(s) is expected from the saved
    /// list, and the live client list doesn't show the device(s) as blocked or customized.
    pub fn empty_means_only_uplook_unpaused(
        &self,
        router_id: &str,
        client_id: Option<u64>,
        config: &Value,
        entries: &[Value],
        live_clients: &[Value],
    ) -> bool {
        if !self.is_empty_confirmed(router_id) || !entries.is_empty() {
            return false;
        }
        if !router_config_is_complete(config) || !rest_of_config_present(config) {
            return false;
        }
        let Some(uplook_cids) = self.empty_ok.only_uplook_pauses.get(router_id) else {
            return false;
        };
        if !client_id.is_some_and(|id| uplook_cids.contains(&id)) {
            return false;
        }
        let previous = self.get(router_id);
        if !previous
            .iter()
            .filter(|e| entry_has_settings(e))
            .all(|e| is_only_uplook_pause_entry(e, uplook_cids))
        {
            return false;
        }
        !live_clients.iter().any(|c| {
            c["blocked"] == true
                || c["givenName"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
                || c["weeklyBlockSchedules"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty())
        })
    }

    /// Update stored entries for `router_id`.
    /// Refuses empty lists and refuses replacing a stored list with one missing any
    /// previously saved device that has a custom name or schedule unless `allow_shorter`
    /// is true (user chose "Save anyway"). Forgets any confirmed-empty answer as soon as
    /// any entry other than Uplook's own pause appears.
    pub fn update(&mut self, router_id: &str, entries: &[Value], allow_shorter: bool) -> bool {
        let folder = self.folder.clone();
        with_configs_lock(folder.as_deref(), || {
            self.reload_unlocked();
            if entries.is_empty() && !allow_shorter {
                return false;
            }
            if !allow_shorter && let Some(existing) = self.routers.get(router_id) {
                let missing_any = existing
                    .iter()
                    .filter(|p| entry_has_settings(p))
                    .any(|prev| {
                        let cid = prev["clientId"].as_u64();
                        let mac = prev["macAddress"].as_str();
                        !entries.iter().any(|cur| entry_matches_id(cur, cid, mac))
                    });
                if missing_any {
                    return false;
                }
            }
            if entries.is_empty() {
                self.routers.remove(router_id);
            } else {
                self.routers.insert(router_id.to_owned(), entries.to_vec());
                self.reconcile_empty_confirmed_unlocked(router_id, entries);
            }
            self.save();
            true
        })
    }

    fn save(&self) {
        let Some(dir) = self.folder.as_deref() else {
            return;
        };
        if !self.unreadable {
            let _ = write_private_json(dir, SAVED_CONFIGS_FILE, &self.routers);
        }
    }

    fn save_empty_confirmed(&self) {
        let Some(dir) = self.folder.as_deref() else {
            return;
        };
        let _ = write_private_json(dir, EMPTY_OK_FILE, &self.empty_ok);
    }
}

const CONFIGS_LOCK_FILE: &str = "router-configs.lock";

fn with_configs_lock<R>(folder: Option<&Path>, f: impl FnOnce() -> R) -> R {
    let Some(dir) = folder else {
        return f();
    };
    if fs::create_dir_all(dir).is_err() {
        return f();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    let path = dir.join(CONFIGS_LOCK_FILE);
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let Ok(file) = options.open(&path) else {
        return f();
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
    }
    let _locked = file.lock().ok();
    let res = f();
    drop(file);
    res
}

#[derive(Debug, Clone)]
pub enum DeviceWriteOutcome {
    Confirmed {
        message: String,
    },
    ConfirmedWithWarning {
        message: String,
    },
    NeedsConfirmEmpty {
        message: String,
        client_id: u64,
        paused: Option<bool>,
        new_name: Option<String>,
        live: Value,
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
    /// Nothing was sent: the router could not be asked just now.
    Unreachable {
        message: String,
        detail: Option<String>,
    },
    /// It was sent, and nobody can say yet whether it took effect.
    Unconfirmed {
        message: String,
        detail: Option<String>,
    },
    /// The router already has it this way, so nothing was sent.
    AlreadySet,
    /// Refused before anything was sent.
    SignedOut,
}

/// What a caller makes of the router's settings as read just before a write.
pub enum Settled {
    /// Send the change.
    No,
    /// There is nothing left to change.
    Yes,
    /// It cannot be told, so nothing should be sent.
    Unknown(String),
}

pub struct DeviceWriteRequest<'a> {
    pub dish_id: &'a str,
    pub router_id: &'a str,
    pub client_id: u64,
    pub paused: Option<bool>,
    pub new_name: Option<&'a str>,
    pub live: &'a Value,
    pub live_clients: &'a [Value],
    pub allow_missing: bool,
    pub lock_folder: Option<&'a Path>,
    pub lock_timeout: Duration,
}

/// Caller-supplied hooks for dish/host checks, lock-wait UI updates, and sign-out state.
pub trait WriteHooks {
    /// Ensure the caller is still targeting the right dish/router (checked before and after pre-read).
    fn still_valid(&self) -> Result<(), String>;
    /// Refuse pausing this computer (checked before pre-read and again right before sending).
    fn check_host(&self, config_entry: Option<&Value>) -> Result<(), String>;
    /// Called with `true` when waiting on another process's router write lock, `false` when done waiting.
    fn on_waiting_lock(&mut self, _waiting: bool) {}
    /// Whether the settings just read already hold the change. Saves reading them twice.
    fn settled(&mut self, _before: &Value, _saved: &mut SavedRouterConfigs) -> Settled {
        Settled::No
    }
    /// Called if Starlink rejects the session.
    fn on_signed_out(&mut self) {}
    /// Called immediately before sending the single write request (after pre-read and checks pass).
    fn before_send(&mut self) -> Result<(), String> {
        Ok(())
    }
}

pub fn is_permanently_blocked(entry: &Value) -> bool {
    entry["weeklyBlockSchedules"]
        .as_array()
        .is_some_and(|s| s.iter().any(|x| x["groupId"] == "_permanent"))
}

pub fn config_entry_label(entry: &Value) -> String {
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

pub fn entry_matches_id(a: &Value, id: Option<u64>, mac: Option<&str>) -> bool {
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

/// Returns true when a saved `clientConfigs` entry carries something worth protecting:
/// a custom name or a schedule (including a permanent pause). Entries with neither have
/// nothing to lose and are not counted as missing.
pub fn entry_has_settings(entry: &Value) -> bool {
    let has_name = entry["givenName"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty());
    let has_schedule = entry["weeklyBlockSchedules"]
        .as_array()
        .is_some_and(|items| !items.is_empty());
    has_name || has_schedule
}

/// Returns true when a `wifiGetConfig` reply includes config fields outside `clientConfigs`.
pub fn rest_of_config_present(config: &Value) -> bool {
    config
        .as_object()
        .is_some_and(|obj| obj.keys().any(|k| k != "clientConfigs"))
}

/// Checks whether any device known to have saved settings or paused state is missing
/// from `current` (comparing against live clients and any earlier `wifiGetConfig` read).
pub fn find_missing_configs(current: &[Value], live: &[Value], previous: &[Value]) -> Vec<String> {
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
        if !entry_has_settings(prev) {
            continue;
        }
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
pub fn find_changed_other_entries(
    before: &[Value],
    after: &[Value],
    target_id: u64,
) -> Vec<String> {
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

/// Safe lock -> pre-read -> verify completeness & host -> write once -> single read-back confirm.
/// Never retries a write and never queues changes while unreachable.
pub fn execute_device_write(
    account: &mut Account,
    saved_configs: &mut SavedRouterConfigs,
    req: &DeviceWriteRequest<'_>,
    hooks: &mut impl WriteHooks,
) -> DeviceWriteOutcome {
    let trimmed_name = req.new_name.map(str::trim);
    if let Some(name) = trimmed_name
        && name.chars().count() > MAX_DEVICE_NAME_CHARS
    {
        return DeviceWriteOutcome::Failed {
            message: format!("Device names must be {MAX_DEVICE_NAME_CHARS} characters or fewer."),
            detail: None,
        };
    }

    if let Err(message) = hooks.still_valid() {
        return DeviceWriteOutcome::Failed {
            message,
            detail: None,
        };
    }

    // 0. Before even reading router config (or waiting for lock), refuse to pause if this
    // computer is unknown or the target is this computer (re-checked again right before sending).
    if req.paused == Some(true)
        && let Err(message) = hooks.check_host(None)
    {
        return DeviceWriteOutcome::Failed {
            message,
            detail: None,
        };
    }

    // Acquire the shared cross-process router write lock (released automatically on drop or crash).
    let _guard = match req.lock_folder {
        Some(folder) => match acquire_router_lock(folder, req.lock_timeout, |waiting| {
            hooks.on_waiting_lock(waiting);
        }) {
            Ok(guard) => Some(guard),
            Err(LockError::TimedOut) => {
                return DeviceWriteOutcome::Unreachable {
                    message: format!(
                        "Timed out after {} seconds waiting for a rule to finish. Nothing was changed — try again.",
                        req.lock_timeout.as_secs()
                    ),
                    detail: None,
                };
            }
            Err(LockError::Io(err)) => {
                return DeviceWriteOutcome::Failed {
                    message: "Couldn't lock router settings, so nothing was changed.".into(),
                    detail: Some(err),
                };
            }
        },
        None => None,
    };

    // Re-read the saved router list under the lock so another process's updates are visible.
    saved_configs.reload();

    let redact = |s: String| {
        s.replace(req.router_id, "the router")
            .replace(req.dish_id, "the dish")
    };

    // 1. Pre-write read immediately before sending.
    let before = match account.router_config(req.router_id) {
        Ok(cfg) => cfg,
        Err(CloudError::SignedOut) => {
            hooks.on_signed_out();
            return DeviceWriteOutcome::SignedOut;
        }
        Err(err) => {
            let message = "Couldn't read current router settings, so nothing was changed.".into();
            let detail = Some(redact(err.to_string()));
            return if err.is_transient() {
                DeviceWriteOutcome::Unreachable { message, detail }
            } else {
                DeviceWriteOutcome::Failed { message, detail }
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
    if let Err(message) = hooks.still_valid() {
        return DeviceWriteOutcome::Failed {
            message,
            detail: None,
        };
    }

    match hooks.settled(&before, saved_configs) {
        Settled::No => {}
        Settled::Yes => return DeviceWriteOutcome::AlreadySet,
        Settled::Unknown(message) => {
            return DeviceWriteOutcome::Failed {
                message,
                detail: None,
            };
        }
    }

    if saved_configs.is_unreadable() {
        if !req.allow_missing {
            return DeviceWriteOutcome::NeedsConfirmMissing {
                message: LIST_UNREADABLE.into(),
                missing: Vec::new(),
                client_id: req.client_id,
                paused: req.paused,
                new_name: trimmed_name.map(str::to_owned),
                live: req.live.clone(),
            };
        }
        if let Err(error) = saved_configs.start_over() {
            return DeviceWriteOutcome::Failed {
                message: "Couldn't set the damaged list aside, so nothing was changed.".into(),
                detail: Some(error.to_string()),
            };
        }
    }

    // 2. Compare `before["clientConfigs"]` against live devices and persisted saved list.
    let raw_list_present =
        matches!(before.get("clientConfigs"), Some(Value::Array(items)) if !items.is_empty());
    let before_entries: Vec<Value> = before["clientConfigs"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let previous: Vec<Value> = saved_configs.get(req.router_id).to_vec();
    if raw_list_present {
        // Keep the "nothing external customized" answer if the only entries are Uplook's own pauses.
        saved_configs.reconcile_empty_confirmed(req.router_id, &before_entries);
    }
    if !raw_list_present && !req.allow_missing {
        let missing = find_missing_configs(&[], req.live_clients, &previous);
        if missing.is_empty() && rest_of_config_present(&before) {
            if !saved_configs.is_empty_confirmed(req.router_id) {
                return DeviceWriteOutcome::NeedsConfirmEmpty {
                    message:
                        "Has any device on this router been renamed, paused or given a schedule?"
                            .into(),
                    client_id: req.client_id,
                    paused: req.paused,
                    new_name: trimmed_name.map(str::to_owned),
                    live: req.live.clone(),
                };
            }
        } else {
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
                client_id: req.client_id,
                paused: req.paused,
                new_name: trimmed_name.map(str::to_owned),
                live: req.live.clone(),
            };
        }
    }
    let missing = find_missing_configs(&before_entries, req.live_clients, &previous);
    if !missing.is_empty() && !req.allow_missing {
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
            client_id: req.client_id,
            paused: req.paused,
            new_name: trimmed_name.map(str::to_owned),
            live: req.live.clone(),
        };
    }
    // Persist every complete config read immediately (not only after a confirmed write).
    // Never replaces with a shorter list unless the user chose "Save anyway".
    if !before_entries.is_empty() {
        saved_configs.update(req.router_id, &before_entries, req.allow_missing);
    }

    // 3. Re-detect this computer's addresses RIGHT before sending a pause.
    if req.paused == Some(true) {
        let config_entry = before_entries
            .iter()
            .find(|c| c["clientId"].as_u64() == Some(req.client_id));
        if let Err(message) = hooks.check_host(config_entry) {
            return DeviceWriteOutcome::Failed {
                message,
                detail: None,
            };
        }
    }

    // Allow callers (e.g., rule engine in Step B) to record intent before sending.
    if let Err(message) = hooks.before_send() {
        return DeviceWriteOutcome::Failed {
            message,
            detail: None,
        };
    }

    // 4. Single narrow write (NEVER retried automatically).
    let write_res = if let Some(want_paused) = req.paused {
        account.set_device_paused(req.router_id, &before, req.client_id, want_paused, req.live)
    } else if let Some(name) = trimmed_name {
        account.rename_device(req.router_id, &before, req.client_id, name, req.live)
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
                status: 500..=599, ..
            } => {
                ambiguous_kind = Some("timeout");
            }
            CloudError::Unreadable(_) => {
                ambiguous_kind = Some("unreadable");
            }
            CloudError::Device(dev) if matches!(dev.http_status, Some(500..=599)) => {
                ambiguous_kind = Some("timeout");
            }
            CloudError::Device(dev) if dev.grpc_status == 14.0 || dev.grpc_status == 4.0 => {
                ambiguous_kind = Some("timeout");
            }
            CloudError::Device(dev)
                if dev.grpc_status == 2.0 && matches!(dev.http_status, None | Some(200..=299)) =>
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
    let after = match account.router_config(req.router_id) {
        Ok(cfg) => cfg,
        Err(CloudError::SignedOut) => {
            hooks.on_signed_out();
            return DeviceWriteOutcome::Unconfirmed {
                message: "Uplook couldn't confirm whether this changed because your login expired. Sign in again and check Network.".into(),
                detail: None,
            };
        }
        Err(err) => {
            if expired_after_send {
                hooks.on_signed_out();
            }
            let msg = if ambiguous_kind.is_some() {
                "Uplook couldn't confirm whether this changed. Check Network before trying again."
            } else {
                "The change was sent, but Uplook couldn't confirm it with your router. Check Network before trying again."
            };
            return DeviceWriteOutcome::Unconfirmed {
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
        hooks.on_signed_out();
    }
    let entry = after_entries
        .iter()
        .find(|c| c["clientId"].as_u64() == Some(req.client_id));
    let other_live: Vec<Value> = req
        .live_clients
        .iter()
        .filter(|c| c["clientId"].as_u64() != Some(req.client_id))
        .cloned()
        .collect();
    let other_prev: Vec<Value> = previous
        .iter()
        .filter(|c| c["clientId"].as_u64() != Some(req.client_id))
        .cloned()
        .collect();
    let unpause_missing_incomplete = req.paused == Some(false)
        && entry.is_none()
        && !(router_config_is_complete(&after)
            && (req.allow_missing
                || (!after_entries.is_empty()
                    && find_missing_configs(&after_entries, &other_live, &other_prev).is_empty())
                || saved_configs.empty_means_only_uplook_unpaused(
                    req.router_id,
                    Some(req.client_id),
                    &after,
                    &after_entries,
                    &other_live,
                )));
    let confirmed = match (req.paused, trimmed_name, entry) {
        (Some(want_paused), _, Some(c)) => is_permanently_blocked(c) == want_paused,
        (Some(false), _, None) => !unpause_missing_incomplete,
        (_, Some(want_name), Some(c)) => c["givenName"].as_str() == Some(want_name),
        _ => false,
    };

    // Compare names and schedules ONLY with the read made just before the write (`before_entries`).
    // Use the saved list from disk (`previous`) only to spot missing devices, and do not warn
    // about ones the user already accepted with "Save anyway".
    let mut changed_others =
        find_changed_other_entries(&before_entries, &after_entries, req.client_id);
    if !req.allow_missing {
        for old in &previous {
            if !entry_has_settings(old) {
                continue;
            }
            let cid = old["clientId"].as_u64();
            if cid == Some(req.client_id) {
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

    // Record/clear Uplook's own pause before reconciling `router-empty-ok.json` so a router
    // that returns to empty after releasing Uplook's pause doesn't ask again.
    if confirmed {
        match req.paused {
            Some(true) => saved_configs.record_uplook_pause(req.router_id, req.client_id),
            Some(false) => saved_configs.remove_uplook_pause(req.router_id, req.client_id),
            None => {}
        }
    }

    // Update the persisted list if this read-back is complete (or user allowed shorter).
    if !after_entries.is_empty() || req.allow_missing {
        saved_configs.update(req.router_id, &after_entries, req.allow_missing);
    }

    if !confirmed {
        if unpause_missing_incomplete {
            let mut msg = "Uplook couldn't confirm this device was unpaused because the router's device list was incomplete or missing.".to_owned();
            if !changed_others.is_empty() {
                msg.push_str(&format!(
                    " Warning: another device's saved settings changed unexpectedly ({}). Check your Starlink app.",
                    changed_others.join(", ")
                ));
            }
            return DeviceWriteOutcome::Unconfirmed {
                message: msg,
                detail: None,
            };
        }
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
            _ => "The router accepted the request, but the change did not take effect.".to_owned(),
        };
        if !changed_others.is_empty() {
            msg.push_str(&format!(
                " Warning: another device's saved settings changed unexpectedly ({}). Check your Starlink app.",
                changed_others.join(", ")
            ));
        }
        return DeviceWriteOutcome::NoEffect { message: msg };
    }

    let base_msg = match (req.paused, trimmed_name, ambiguous_kind) {
        (Some(true), _, Some("timeout")) => {
            "The request timed out while waiting, but your router confirmed the device is paused."
                .to_owned()
        }
        (Some(false), _, Some("timeout")) => {
            "The request timed out while waiting, but your router confirmed the device is unpaused."
                .to_owned()
        }
        (_, Some(n), Some("timeout")) => {
            format!(
                "The request timed out while waiting, but your router confirmed the name \"{n}\"."
            )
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

pub const SAVED_MESH_CONFIGS_FILE: &str = "router-mesh-configs.json";

/// Per-router last complete `meshConfigs` map, stored on disk with user-only permissions
/// (`0600` on Unix) so missing/shortened mesh lists are caught even across restarts.
#[derive(Debug, Default)]
pub struct SavedMeshConfigs {
    folder: Option<PathBuf>,
    routers: HashMap<String, serde_json::Map<String, Value>>,
    unreadable: bool,
}

impl SavedMeshConfigs {
    pub fn load(folder: Option<PathBuf>) -> Self {
        let mut saved = Self {
            folder,
            ..Self::default()
        };
        saved.reload();
        saved
    }

    pub fn is_unreadable(&self) -> bool {
        self.unreadable
    }

    /// The user chose to go on without it.
    pub fn start_over(&mut self) -> std::io::Result<()> {
        if let Some(dir) = self.folder.as_deref() {
            set_aside(dir, SAVED_MESH_CONFIGS_FILE)?;
        }
        self.unreadable = false;
        Ok(())
    }

    pub fn reload(&mut self) {
        let Some(dir) = self.folder.as_deref() else {
            return;
        };
        let read = read_saved(dir, SAVED_MESH_CONFIGS_FILE);
        self.unreadable = read.is_none();
        if let Some(routers) = read {
            self.routers = routers;
        }
    }

    pub fn get(&self, router_id: &str) -> Option<&serde_json::Map<String, Value>> {
        self.routers.get(router_id)
    }

    /// Return human-readable names for any previously saved mesh nodes absent from `current`.
    pub fn missing_nodes(
        &self,
        router_id: &str,
        current: &serde_json::Map<String, Value>,
    ) -> Vec<String> {
        let Some(existing) = self.routers.get(router_id) else {
            return Vec::new();
        };
        find_missing_mesh_nodes(existing, current)
    }

    /// Update stored mesh nodes for `router_id`. Refuses empty or shortened maps unless
    /// `allow_shorter` is true (user confirmed sending anyway).
    pub fn update(
        &mut self,
        router_id: &str,
        entries: &serde_json::Map<String, Value>,
        allow_shorter: bool,
    ) -> bool {
        if entries.is_empty() && !allow_shorter {
            return false;
        }
        if !allow_shorter
            && let Some(existing) = self.routers.get(router_id)
            && existing.keys().any(|k| !entries.contains_key(k))
        {
            return false;
        }
        if entries.is_empty() {
            self.routers.remove(router_id);
        } else {
            self.routers.insert(router_id.to_owned(), entries.clone());
        }
        if let Some(dir) = self.folder.as_deref().filter(|_| !self.unreadable) {
            let _ = write_private_json(dir, SAVED_MESH_CONFIGS_FILE, &self.routers);
        }
        true
    }
}

/// Human-readable labels for mesh nodes present in `expected` but absent from `current`.
pub fn find_missing_mesh_nodes(
    expected: &serde_json::Map<String, Value>,
    current: &serde_json::Map<String, Value>,
) -> Vec<String> {
    let mut missing = Vec::new();
    for (id, node) in expected {
        if !current.contains_key(id) {
            let label = node["displayName"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| "Unnamed mesh node".into());
            missing.push(label);
        }
    }
    missing.sort();
    missing
}
