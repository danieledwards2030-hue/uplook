//! History kept in the background: a second copy of the app, started by the system,
//! that reads the dish through the user's account and writes what it learns to disk.

pub mod autostart;
pub mod backup;
pub mod device_notify;
pub mod dish_settings;
pub mod energy_prefs;
mod file_cache;
mod former;
pub mod host;
pub mod migrate;
pub mod notify;
mod record;
pub mod rules;
pub mod setup_state;
mod shared_json;
mod store;
mod usage;
#[cfg(windows)]
mod windows_registry;

pub use file_cache::FileCache;
pub use former::carry_over;
pub use record::{Report, account, is_running, run};
pub use store::{
    ClientDailyUsage, ClientSpeedPoint, FirmwareEntry, RuleLogEntry, SkySnapshot, SpeedTestResult,
    Store,
};
pub use usage::{Usage, is_device};

use std::path::PathBuf;
use std::sync::OnceLock;

/// The folder's name for unsandboxed builds.
#[cfg(not(all(target_os = "macos", feature = "app-store")))]
const NAME: &str = "uplook";

/// Shared App Group identifier for Mac App Store builds.
#[cfg(all(target_os = "macos", feature = "app-store"))]
pub const APP_GROUP: &str = "group.net.etherealpulse.uplook.shared";

pub(crate) fn now_ms() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64
}

/// Where the login, history, rules, preferences and locks are kept. Asked for on every frame,
/// so it is found and made private only once.
pub fn folder() -> Result<PathBuf, String> {
    static FOUND: OnceLock<PathBuf> = OnceLock::new();
    if let Some(folder) = FOUND.get() {
        return Ok(folder.clone());
    }
    let folder = find_folder()?;
    Ok(FOUND.get_or_init(|| folder).clone())
}

#[cfg(all(target_os = "macos", feature = "app-store"))]
fn find_folder() -> Result<PathBuf, String> {
    use objc2_foundation::{NSFileManager, NSString};
    let fm = NSFileManager::defaultManager();
    let gid = NSString::from_str(APP_GROUP);
    let url = fm
        .containerURLForSecurityApplicationGroupIdentifier(&gid)
        .ok_or("macOS did not return the shared App Group container")?;
    let path = url
        .path()
        .ok_or("shared App Group container has no filesystem path")?;
    let folder = PathBuf::from(path.to_string()).join("uplook");
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let private = std::fs::Permissions::from_mode(0o700);
        let _ = std::fs::set_permissions(&folder, private);
    }
    Ok(folder)
}

#[cfg(not(all(target_os = "macos", feature = "app-store")))]
fn find_folder() -> Result<PathBuf, String> {
    let folder = dirs::data_local_dir()
        .ok_or("this system names no folder for app data")?
        .join(NAME);
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let private = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(&folder, private).map_err(|error| error.to_string())?;
    }
    Ok(folder)
}
