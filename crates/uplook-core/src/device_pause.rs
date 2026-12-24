//! Which devices are owed a pause or a release, given what the router was last told.
//! Deciding only: nothing here talks to the router.

use crate::data_meter::MeterRule;
use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PauseState {
    None,
    Pending,
    Applied,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PauseAction {
    Pause,
    Release,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePause {
    pub client_key: String,
    pub state: PauseState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempted: Option<PauseAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// When the router was first seen to be blocking it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_ms: Option<f64>,
    /// Someone let the device back on by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overridden: Option<bool>,
}

impl DevicePause {
    fn retry_due(&self, now_ms: f64, retry_ms: f64) -> bool {
        now_ms - self.checked_ms.unwrap_or(0.0) >= retry_ms
    }

    /// An action not yet tried is due at once; a repeat waits.
    fn due(&self, action: PauseAction, now_ms: f64, retry_ms: f64) -> bool {
        self.attempted != Some(action) || self.retry_due(now_ms, retry_ms)
    }

    fn is_overridden(&self) -> bool {
        self.overridden == Some(true)
    }
}

pub type DevicePauses = IndexMap<String, DevicePause>;

pub fn device_held(rules: &[MeterRule], client_key: &str) -> bool {
    rules
        .iter()
        .any(|rule| rule.client_key == client_key && rule.holds_device())
}

pub fn devices_owed_pause(rules: &[MeterRule]) -> Vec<String> {
    let owed = rules
        .iter()
        .filter(|rule| rule.auto_pause && rule.holds_device())
        .map(|rule| rule.client_key.clone());
    owed.collect::<IndexSet<_>>().into_iter().collect()
}

pub fn pauses_owed(
    rules: &[MeterRule],
    pauses: &DevicePauses,
    now_ms: f64,
    retry_ms: f64,
) -> Vec<String> {
    let mut owed = devices_owed_pause(rules);
    owed.retain(|key| {
        pauses.get(key).is_none_or(|pause| {
            let landed = pause.state == PauseState::Applied && pause.confirmed_ms.is_some();
            !pause.is_overridden() && !landed && pause.due(PauseAction::Pause, now_ms, retry_ms)
        })
    });
    owed
}

pub fn releases_owed(
    rules: &[MeterRule],
    pauses: &DevicePauses,
    now_ms: f64,
    retry_ms: f64,
) -> Vec<String> {
    let owed = pauses.values().filter(|pause| {
        let blocked = match pause.state {
            PauseState::Applied => true,
            // A pause never answered for may have landed all the same.
            PauseState::Pending => pause.retry_due(now_ms, retry_ms),
            PauseState::None | PauseState::Failed => false,
        };
        blocked
            && !device_held(rules, &pause.client_key)
            && pause.due(PauseAction::Release, now_ms, retry_ms)
    });
    owed.map(|pause| pause.client_key.clone()).collect()
}

/// Forgets a hand release once the rule it went against has let go. Says whether
/// anything changed.
pub fn clear_settled_overrides(pauses: &mut DevicePauses, rules: &[MeterRule]) -> bool {
    let mut changed = false;
    for pause in pauses.values_mut() {
        if pause.is_overridden() && !device_held(rules, &pause.client_key) {
            pause.overridden = None;
            changed = true;
        }
    }
    changed
}

fn applied_where(
    pauses: &DevicePauses,
    blocked: &HashMap<String, bool>,
    confirmed: bool,
    reported: bool,
) -> Vec<String> {
    pauses
        .values()
        .filter(|pause| pause.state == PauseState::Applied)
        .filter(|pause| pause.confirmed_ms.is_some() == confirmed)
        .filter(|pause| blocked.get(&pause.client_key) == Some(&reported))
        .map(|pause| pause.client_key.clone())
        .collect()
}

/// Pauses the router now shows for the first time.
pub fn blocks_landed(pauses: &DevicePauses, blocked: &HashMap<String, bool>) -> Vec<String> {
    applied_where(pauses, blocked, false, true)
}

/// Devices seen paused that the router no longer blocks: someone let them back on.
pub fn released_by_hand(pauses: &DevicePauses, blocked: &HashMap<String, bool>) -> Vec<String> {
    applied_where(pauses, blocked, true, false)
}

/// Records a pause. Says whether anything changed.
pub fn note_pause(pauses: &mut DevicePauses, pause: DevicePause) -> bool {
    let changed = pauses.get(&pause.client_key) != Some(&pause);
    pauses.insert(pause.client_key.clone(), pause);
    changed
}

/// Drops devices with nothing pending and no rule. Says whether anything changed.
pub fn forget_settled(pauses: &mut DevicePauses, rules: &[MeterRule]) -> bool {
    let before = pauses.len();
    pauses.retain(|_, pause| {
        pause.state != PauseState::None
            || rules.iter().any(|rule| rule.client_key == pause.client_key)
    });
    pauses.len() != before
}
