//! History kept in the background: a second copy of the app, started by the system,
//! that reads the dish through the user's account and writes what it learns to disk.

pub mod autostart;
pub mod dish_settings;
mod former;
pub mod host;
pub mod notify;
mod record;
pub mod rules;
mod store;
mod usage;

pub use former::carry_over;
pub use record::{Report, account, is_running, run};
pub use store::{SkySnapshot, Store};
pub use usage::{Usage, is_device};

use std::path::PathBuf;

/// The folder's name.
const NAME: &str = "uplook";

pub(crate) fn now_ms() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64
}

/// Where the login and the history are kept.
pub fn folder() -> Result<PathBuf, String> {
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
