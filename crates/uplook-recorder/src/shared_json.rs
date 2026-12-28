//! Small private JSON files that both the app and the background recorder change.
//!
//! Every change takes a lock and starts from what is on disk, so neither process can put
//! back an old copy over the other's.

use serde::{Serialize, de::DeserializeOwned};
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::Path;
use uplook_cloud::write_private_json;

/// What is on disk, or the default if there is nothing readable.
pub(crate) fn load<T: DeserializeOwned + Default>(folder: &Path, name: &str) -> T {
    fs::read_to_string(folder.join(name))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Change the file under its lock and return what `change` returned, once it is saved.
pub(crate) fn update<T, R>(
    folder: &Path,
    name: &str,
    lock_name: &str,
    change: impl FnOnce(&mut T) -> R,
) -> Result<R, String>
where
    T: Serialize + DeserializeOwned + Default,
{
    // Not truncated: Windows can refuse that while another process holds the lock.
    let mut options = File::options();
    options.write(true).create(true).truncate(false);
    let lock = options
        .open(folder.join(lock_name))
        .map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| e.to_string())?;
    // Damaged is put aside, not lost. One that cannot be read just now is left alone.
    let mut data = match fs::read_to_string(folder.join(name)) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|_| {
            let _ = fs::rename(folder.join(name), folder.join(format!("{name}.unreadable")));
            T::default()
        }),
        Err(e) if e.kind() == ErrorKind::NotFound => T::default(),
        Err(e) => return Err(e.to_string()),
    };
    let out = change(&mut data);
    let saved = write_private_json(folder, name, &data).map_err(|e| e.to_string());
    let _ = lock.unlock();
    saved.map(|()| out)
}
