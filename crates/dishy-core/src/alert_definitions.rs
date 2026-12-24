//! Every alert the app knows: the dish's and router's own flags, and its own checks.

use crate::telemetry::Severity::{self, Advisory, Critical, Warning};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::sync::LazyLock;

type Text = Cow<'static, str>;

/// What an alert is and how it is announced. The texts are translation keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertSpec {
    pub key: Text,
    pub ok: Text,
    pub firing: Text,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advice: Option<Text>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vars: Option<IndexMap<String, String>>,
    pub severity: Severity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<bool>,
    /// Unless this is false, one that notifies also says when it is over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_clear: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertSource {
    Dish,
    Router,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertState {
    #[serde(flatten)]
    pub spec: AlertSpec,
    pub source: AlertSource,
    pub active: bool,
}

pub const THERMAL_ALERT_KEYS: [&str; 3] = [
    "thermalThrottle",
    "thermalShutdown",
    "powerSupplyThermalThrottle",
];
pub const DISH_UNREACHABLE: &str = "dishUnreachable";
pub const ROUTER_UNREACHABLE: &str = "routerUnreachable";

/// Key, severity, whether it notifies, whether it comes with advice.
type Row = (&'static str, Severity, bool, bool);

const DISH_ROWS: [Row; 20] = [
    ("dishWaterDetected", Critical, true, false),
    ("routerWaterDetected", Critical, true, false),
    ("thermalShutdown", Critical, true, false),
    ("noEthernetLink", Critical, true, false),
    ("motorsStuck", Critical, true, false),
    ("thermalThrottle", Warning, true, false),
    ("powerSupplyThermalThrottle", Warning, true, false),
    ("slowEthernetSpeeds", Warning, true, false),
    ("slowEthernetSpeeds100", Warning, false, true),
    ("upsuRouterPortSlow", Warning, false, false),
    ("mastNotNearVertical", Warning, false, false),
    ("lowMotorCurrent", Warning, false, false),
    ("lowerSignalThanPredicted", Warning, false, true),
    ("dbfTelemStale", Warning, false, false),
    ("unexpectedLocation", Warning, false, false),
    ("obstructionMapReset", Advisory, false, false),
    ("roaming", Advisory, false, false),
    ("isHeating", Advisory, false, false),
    ("isPowerSaveIdle", Advisory, false, false),
    ("installPending", Advisory, false, false),
];

const ROUTER_ROWS: [Row; 21] = [
    ("poeFuseBlown", Critical, true, false),
    ("poeVinOvervoltage", Critical, true, false),
    ("poeVinUndervoltage", Critical, true, false),
    ("poeRouterOvercurrent", Critical, true, false),
    ("poeOnDishUnreachable", Critical, true, false),
    ("ethSwitchError", Critical, true, false),
    ("wanEthPoorConnection", Warning, true, false),
    ("highCablePingDropRate", Warning, true, true),
    ("thermalThrottle", Warning, true, false),
    ("meshUnreliableBackhaul", Warning, false, false),
    ("meshTopologyChangingOften", Warning, false, false),
    ("lanEthSlowLink10", Warning, false, false),
    ("lanEthSlowLink100", Warning, false, false),
    ("wiredMeshNotUsingWanIface", Warning, false, false),
    ("poeOffCurrentNominal", Warning, false, false),
    ("radiusMissingProcess", Warning, false, false),
    ("installPending", Advisory, false, false),
    ("freshlyFused", Advisory, false, false),
    ("sandboxDisabled", Advisory, false, false),
    ("onlyOverflightBlocked", Advisory, false, false),
    ("offlineNetworksDisabled", Advisory, false, false),
];

const SYSTEM_ROWS: [Row; 5] = [
    ("dishUnreachable", Critical, true, true),
    ("routerUnreachable", Warning, true, false),
    ("starlinkOutage", Critical, true, true),
    ("recorderOff", Advisory, false, false),
    ("historianDown", Warning, true, false),
];

fn specs(device: &str, rows: &[Row]) -> Vec<AlertSpec> {
    rows.iter()
        .map(|&(key, severity, notify, advice)| {
            let text = |part| Cow::Owned(format!("alerts.{device}.{key}.{part}"));
            AlertSpec {
                key: key.into(),
                ok: text("ok"),
                firing: text("firing"),
                advice: advice.then(|| text("advice")),
                vars: None,
                severity,
                notify: notify.then_some(true),
                notify_clear: None,
            }
        })
        .collect()
}

pub static DISH_ALERTS: LazyLock<Vec<AlertSpec>> = LazyLock::new(|| specs("dish", &DISH_ROWS));
pub static ROUTER_ALERTS: LazyLock<Vec<AlertSpec>> =
    LazyLock::new(|| specs("router", &ROUTER_ROWS));
pub static SYSTEM_ALERTS: LazyLock<Vec<AlertSpec>> =
    LazyLock::new(|| specs("system", &SYSTEM_ROWS));

impl AlertSource {
    pub fn specs(self) -> &'static [AlertSpec] {
        match self {
            Self::Dish => &DISH_ALERTS,
            Self::Router => &ROUTER_ALERTS,
            Self::System => &SYSTEM_ALERTS,
        }
    }

    pub fn spec(self, key: &str) -> Option<&'static AlertSpec> {
        self.specs().iter().find(|spec| spec.key == key)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Dish => "dish",
            Self::Router => "router",
            Self::System => "system",
        }
    }
}

impl AlertSpec {
    pub fn firing_from(&self, source: AlertSource) -> AlertState {
        AlertState {
            spec: self.clone(),
            source,
            active: true,
        }
    }
}

/// A device's flags by name; one it does not mention is off.
pub type AlertFlags = IndexMap<String, bool>;

pub fn resolve_alerts(
    specs: &[AlertSpec],
    flags: Option<&AlertFlags>,
    source: AlertSource,
) -> Vec<AlertState> {
    let active =
        |spec: &AlertSpec| flags.and_then(|flags| flags.get(spec.key.as_ref())) == Some(&true);
    specs
        .iter()
        .map(|spec| AlertState {
            active: active(spec),
            ..spec.firing_from(source)
        })
        .collect()
}

/// Worst first, otherwise in the order given.
pub fn sort_by_severity(states: &mut [AlertState]) {
    states.sort_by_key(|state| match state.spec.severity {
        Critical => 0,
        Warning => 1,
        Advisory => 2,
    });
}
