//! The app was called dishylink-rs before. What it kept is carried over, once.

use crate::autostart;
use crate::record::is_running;
use std::fs;
use std::time::Duration;

const FORMER: &str = "dishylink-rs";
/// The former recorder looks around every fifteen seconds, where nothing can stop it
/// at once.
const PATIENCE: u32 = 40;

/// Call before anything else opens the folder.
pub fn carry_over() -> Result<(), String> {
    let base = dirs::data_local_dir().ok_or("this system names no folder for app data")?;
    let (from, to) = (base.join(FORMER), base.join(crate::NAME));
    // An empty new folder is in the way of nothing. A used one is not to be touched.
    if !from.exists() || (to.exists() && fs::remove_dir(&to).is_err()) {
        return Ok(());
    }
    // It must be gone first: two would record the same dish and fight over the login.
    let was_off = autostart::is_off(&from);
    autostart::remove_entry(&format!("{FORMER}.recorder"));
    if is_running(&from) {
        autostart::mark_off(&from)?;
        let gone = (0..PATIENCE).any(|_| {
            std::thread::sleep(Duration::from_millis(500));
            !is_running(&from)
        });
        if !was_off {
            autostart::unmark_off(&from);
        }
        if !gone {
            return Err(
                "The recorder from before the app was renamed is still running. \
                        Restart your computer, then open Uplook again."
                    .into(),
            );
        }
    }
    fs::rename(&from, &to)
        .map_err(|error| format!("Your history could not be moved to its new folder: {error}"))
}
