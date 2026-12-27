//! How far the user is through the Setup Helper, for each dish.
//!
//! The app writes the steps; the recorder clears a sky reminder when it sends it.

use crate::shared_json;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;

const FILE_NAME: &str = "setup-helper.json";
const LOCK_NAME: &str = "setup-helper.lock";

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct DishSetupProgress {
    #[serde(default)]
    pub step: usize,
    #[serde(default)]
    pub completed: HashSet<usize>,
    #[serde(default)]
    pub skipped: HashSet<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sky_reminder_ms: Option<f64>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SetupHelperFile {
    #[serde(default)]
    pub offered_once: bool,
    #[serde(default)]
    pub dishes: HashMap<String, DishSetupProgress>,
}

impl SetupHelperFile {
    /// Remove the reminders that are due and say how many there were.
    fn take_due(&mut self, now_ms: f64) -> usize {
        self.dishes
            .values_mut()
            .filter_map(|dish| {
                dish.sky_reminder_ms
                    .take_if(|due_ms| now_ms >= *due_ms)
                    .map(|_| ())
            })
            .count()
    }
}

pub fn load(folder: &Path) -> SetupHelperFile {
    shared_json::load(folder, FILE_NAME)
}

/// Change the file on disk and return it as it now is.
pub fn update(
    folder: &Path,
    change: impl FnOnce(&mut SetupHelperFile),
) -> Result<SetupHelperFile, String> {
    shared_json::update(
        folder,
        FILE_NAME,
        LOCK_NAME,
        |data: &mut SetupHelperFile| {
            change(data);
            data.clone()
        },
    )
}

/// How many sky reminders came due. Each is counted once, and only if that was saved.
pub(crate) fn take_due_reminders(folder: &Path, now_ms: f64) -> usize {
    if load(folder).take_due(now_ms) == 0 {
        return 0;
    }
    shared_json::update(
        folder,
        FILE_NAME,
        LOCK_NAME,
        |data: &mut SetupHelperFile| data.take_due(now_ms),
    )
    .unwrap_or(0)
}
