//! Turns readings into alerts firing and clearing, and into notifications.

use crate::alert_definitions::{
    AlertFlags, AlertSource, AlertState, DISH_UNREACHABLE, ROUTER_UNREACHABLE, resolve_alerts,
    sort_by_severity,
};
use crate::router_presence::RouterPresence;
use crate::telemetry::Severity;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// No flags means the dish did not answer.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DishReading {
    pub alerts: Option<AlertFlags>,
    pub at_ms: f64,
    #[serde(default)]
    pub eth_speed_mbps: Option<f64>,
    #[serde(default)]
    pub router_presence: Option<RouterPresence>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouterReading {
    pub alerts: Option<AlertFlags>,
    pub at_ms: f64,
}

/// The app's own checks. Only the ones named are changed.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemReading {
    pub alerts: AlertFlags,
    pub at_ms: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AlertObservation {
    pub dish: Option<DishReading>,
    pub router: Option<RouterReading>,
    pub system: Option<SystemReading>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransitionKind {
    Fired,
    Cleared,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertTransition {
    pub kind: TransitionKind,
    pub source: AlertSource,
    pub key: String,
    pub at_ms: f64,
    pub spec: AlertState,
}

/// An alert that was firing when the app last closed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AlertId {
    pub source: AlertSource,
    pub key: String,
}

impl AlertId {
    fn new(source: AlertSource, key: &str) -> Self {
        Self {
            source,
            key: key.to_owned(),
        }
    }
    fn of(alert: &AlertState) -> Self {
        Self::new(alert.source, &alert.spec.key)
    }
}

pub struct AlertEngine {
    firing: IndexMap<AlertId, AlertState>,
    dish_checks: Vec<AlertState>,
    router_checks: Vec<AlertState>,
    router_presence: Option<RouterPresence>,
}

impl Default for AlertEngine {
    fn default() -> Self {
        Self::new(&[])
    }
}

fn checks(source: AlertSource, flags: Option<&AlertFlags>) -> Vec<AlertState> {
    resolve_alerts(source.specs(), flags, source)
}

fn system_alert(key: &str) -> Option<AlertState> {
    let spec = AlertSource::System.spec(key)?;
    Some(spec.firing_from(AlertSource::System))
}

impl AlertEngine {
    /// Alerts already firing are held without being announced again.
    pub fn new(already_firing: &[AlertId]) -> Self {
        let restored = already_firing.iter().filter_map(|id| {
            let spec = id.source.spec(&id.key)?;
            Some((id.clone(), spec.firing_from(id.source)))
        });
        Self {
            firing: restored.collect(),
            dish_checks: checks(AlertSource::Dish, None),
            router_checks: checks(AlertSource::Router, None),
            router_presence: None,
        }
    }

    pub fn update(&mut self, observation: &AlertObservation) -> Vec<AlertTransition> {
        let mut transitions = Vec::new();
        if let Some(dish) = &observation.dish {
            if let Some(flags) = &dish.alerts {
                self.dish_checks = checks(AlertSource::Dish, Some(flags));
                // The flag can stay on after the link is back.
                if dish.eth_speed_mbps.is_some_and(|speed| speed > 0.0) {
                    for check in &mut self.dish_checks {
                        check.active &= check.spec.key != "noEthernetLink";
                    }
                }
                self.router_presence = dish.router_presence.or(self.router_presence);
            }
            let desired = match dish.alerts {
                Some(_) => active(&self.dish_checks),
                None => self.held_with(AlertSource::Dish, system_alert(DISH_UNREACHABLE)),
            };
            transitions.extend(self.reconcile_device(
                AlertSource::Dish,
                DISH_UNREACHABLE,
                desired,
                dish.at_ms,
            ));
        }
        if let Some(router) = &observation.router {
            if let Some(flags) = &router.alerts {
                self.router_checks = checks(AlertSource::Router, Some(flags));
            }
            let expected = self
                .router_presence
                .is_some_and(RouterPresence::silence_expected);
            let unreachable = system_alert(ROUTER_UNREACHABLE).filter(|_| !expected);
            let desired = match router.alerts {
                Some(_) => active(&self.router_checks),
                None => self.held_with(AlertSource::Router, unreachable),
            };
            transitions.extend(self.reconcile_device(
                AlertSource::Router,
                ROUTER_UNREACHABLE,
                desired,
                router.at_ms,
            ));
        }
        if let Some(system) = &observation.system {
            let named = |id: &AlertId| {
                id.source == AlertSource::System && system.alerts.contains_key(&id.key)
            };
            let on = system.alerts.iter().filter(|(_, active)| **active);
            let desired = on.filter_map(|(key, _)| system_alert(key)).collect();
            transitions.extend(self.reconcile(named, desired, system.at_ms));
        }
        transitions
    }

    /// A device that does not answer keeps the alerts it had.
    fn held_with(&self, source: AlertSource, extra: Option<AlertState>) -> Vec<AlertState> {
        let held = self.firing.values().filter(|alert| alert.source == source);
        held.cloned().chain(extra).collect()
    }

    fn reconcile_device(
        &mut self,
        source: AlertSource,
        unreachable: &str,
        desired: Vec<AlertState>,
        at_ms: f64,
    ) -> Vec<AlertTransition> {
        let theirs = |id: &AlertId| {
            id.source == source || (id.source == AlertSource::System && id.key == unreachable)
        };
        self.reconcile(theirs, desired, at_ms)
    }

    /// Makes the alerts in scope match `desired`, and says what changed.
    fn reconcile(
        &mut self,
        in_scope: impl Fn(&AlertId) -> bool,
        desired: Vec<AlertState>,
        at_ms: f64,
    ) -> Vec<AlertTransition> {
        let transition = |kind, alert: &AlertState| AlertTransition {
            kind,
            source: alert.source,
            key: alert.spec.key.to_string(),
            at_ms,
            spec: alert.clone(),
        };
        let current: IndexMap<_, _> = desired
            .into_iter()
            .map(|alert| (AlertId::of(&alert), alert))
            .collect();
        let mut transitions = Vec::new();
        for (id, alert) in &current {
            if !self.firing.contains_key(id) {
                transitions.push(transition(TransitionKind::Fired, alert));
            }
        }
        self.firing.retain(|id, alert| {
            let keep = !in_scope(id) || current.contains_key(id);
            if !keep {
                transitions.push(transition(TransitionKind::Cleared, alert));
            }
            keep
        });
        self.firing.extend(current);
        transitions
    }

    /// Everything firing now, worst first.
    pub fn active_alerts(&self) -> Vec<AlertState> {
        let mut states: Vec<_> = self.firing.values().cloned().collect();
        sort_by_severity(&mut states);
        states
    }

    /// Every check on the dish and router as last read, firing or not.
    pub fn status_list(&self) -> Vec<&AlertState> {
        self.dish_checks.iter().chain(&self.router_checks).collect()
    }
}

fn active(checks: &[AlertState]) -> Vec<AlertState> {
    checks
        .iter()
        .filter(|check| check.active)
        .cloned()
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertNotification {
    /// Identifies it to the throttle, and to the system to replace an older one.
    pub key: String,
    pub title: String,
    pub body: String,
    pub severity: Severity,
    pub cleared: bool,
}

/// Turns a translation key and its variables into text.
pub type Translate<'a> = &'a dyn Fn(&str, &IndexMap<String, String>) -> String;

/// The notification for a transition, if it is one worth interrupting for.
pub fn describe_transition(
    transition: &AlertTransition,
    translate: Translate,
) -> Option<AlertNotification> {
    let spec = &transition.spec.spec;
    let cleared = transition.kind == TransitionKind::Cleared;
    if spec.notify != Some(true) || (cleared && spec.notify_clear == Some(false)) {
        return None;
    }
    let none = IndexMap::new();
    let device = match transition.source {
        AlertSource::Dish => "alerts.deviceDish",
        AlertSource::Router => "alerts.deviceRouter",
        AlertSource::System => "alerts.deviceApp",
    };
    let device = IndexMap::from([("device".to_owned(), translate(device, &none))]);
    let (title, body, ending) = if cleared {
        ("alerts.clearedTitle", &spec.ok, "-cleared")
    } else {
        ("alerts.firingTitle", &spec.firing, "")
    };
    let source = transition.source.name();
    Some(AlertNotification {
        key: format!("alert-{source}:{}{ending}", transition.key),
        title: translate(title, &device),
        body: translate(body, spec.vars.as_ref().unwrap_or(&none)),
        severity: spec.severity,
        cleared,
    })
}

/// Whether notifications are wanted, and whether this system will show them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationState {
    /// None until the person has chosen.
    pub wanted: Option<bool>,
    pub deliverable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl NotificationState {
    pub fn requested(&self) -> bool {
        self.wanted == Some(true)
    }

    /// Why wanted notifications will not appear.
    pub fn problem(&self) -> Option<&str> {
        let blocked = self.requested() && !self.deliverable;
        self.reason.as_deref().filter(|_| blocked)
    }
}

pub const NOTIFICATION_THROTTLE_MS: f64 = 60_000.0;

/// Lets each notification through at most once per window.
#[derive(Debug, Clone)]
pub struct NotificationThrottle {
    window_ms: f64,
    sent_at: HashMap<String, f64>,
}

impl Default for NotificationThrottle {
    fn default() -> Self {
        Self::new(NOTIFICATION_THROTTLE_MS)
    }
}

impl NotificationThrottle {
    pub fn new(window_ms: f64) -> Self {
        Self {
            window_ms,
            sent_at: HashMap::new(),
        }
    }

    pub fn allow(&mut self, key: &str, now_ms: f64) -> bool {
        let sent = self.sent_at.get(key);
        if sent.is_some_and(|sent| now_ms - sent < self.window_ms) {
            return false;
        }
        self.sent_at.insert(key.to_owned(), now_ms);
        true
    }
}
