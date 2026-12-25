//! Redacted debug snapshot builder for Part 5B ("Copy debug data").
//! Uses an explicit ALLOWLIST of safe fields (never a blocklist), reads only data
//! already in memory (zero network requests), and leaves out `wifi.config`,
//! IPv4/IPv6 addresses, ports, prefixes, DHCP/HTTP domains, TLS certificates,
//! device IDs, serial numbers, MAC addresses, WiFi names, passwords, GPS, and
//! device names.

use serde_json::{Map, Value, json};
use uplook_recorder::dish_settings::DishConfigState;

/// Copy only explicitly named boolean/numeric/enum fields from `src` into `dst`.
fn copy_primitives(src: &Value, dst: &mut Map<String, Value>, keys: &[&str]) {
    let Some(obj) = src.as_object() else {
        return;
    };
    for &k in keys {
        if let Some(v) = obj.get(k)
            && matches!(v, Value::Bool(_) | Value::Number(_))
        {
            dst.insert(k.to_owned(), v.clone());
        }
    }
}

/// Copy only explicitly named safe string/enum values that do not contain address,
/// prefix, port, email, or device-ID characters/patterns.
fn copy_safe_strings(src: &Value, dst: &mut Map<String, Value>, keys: &[&str]) {
    let Some(obj) = src.as_object() else {
        return;
    };
    for &k in keys {
        if let Some(Value::String(s)) = obj.get(k)
            && is_safe_scalar_string(s)
        {
            dst.insert(k.to_owned(), Value::String(s.clone()));
        }
    }
}

fn contains_embedded_id(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    for (i, _) in lower.char_indices() {
        let at_boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if !at_boundary {
            continue;
        }
        let rest = &lower[i..];
        if rest.starts_with("router-")
            || rest.starts_with("acc-")
            || rest.starts_with("ast-")
            || rest.starts_with("ut-")
        {
            return true;
        }
        if let Some(after_ut) = rest.strip_prefix("ut") {
            let digits = after_ut.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits >= 6 {
                return true;
            }
        }
        if let Some(after_kit) = rest.strip_prefix("kit")
            && (after_kit.starts_with('-')
                || after_kit.as_bytes().first().is_some_and(u8::is_ascii_digit))
        {
            return true;
        }
    }
    false
}

fn is_safe_scalar_string(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() || t.len() > 64 {
        return false;
    }
    let lower = t.to_ascii_lowercase();
    if t.contains('@')
        || t.contains(':')
        || t.contains('/')
        || t.contains(' ')
        || contains_embedded_id(&lower)
    {
        return false;
    }
    // Reject bare IPv4 strings (e.g., "192.0.2.1").
    let octets: Vec<&str> = t.split('.').collect();
    !(octets.len() == 4 && octets.iter().all(|o| o.parse::<u8>().is_ok()))
}

fn allowlist_bool_map(src: &Value, keys: &[&str]) -> Option<Value> {
    let obj = src.as_object()?;
    let mut out = Map::new();
    for &k in keys {
        if let Some(Value::Bool(b)) = obj.get(k) {
            out.insert(k.to_owned(), Value::Bool(*b));
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

fn allowlist_device_info(src: &Value) -> Option<Value> {
    if !src.is_object() {
        return None;
    }
    let mut out = Map::new();
    // Explicitly excludes `id`, `buildId`, and any freeform identifier fields.
    copy_safe_strings(
        src,
        &mut out,
        &[
            "hardwareVersion",
            "softwareVersion",
            "manufacturedVersion",
            "countryCode",
            "hardwareIndex",
        ],
    );
    copy_primitives(
        src,
        &mut out,
        &[
            "boardRev",
            "generationNumber",
            "utcOffsetS",
            "softwarePartitionsEqual",
            "isDev",
            "bootcount",
            "antiRollbackVersion",
            "isHitl",
            "dishCohoused",
        ],
    );
    (!out.is_empty()).then_some(Value::Object(out))
}

fn allowlist_device_state(src: &Value) -> Option<Value> {
    let uptime = src.get("uptimeS")?;
    let mut out = Map::new();
    match uptime {
        Value::Number(_) => {
            out.insert("uptimeS".into(), uptime.clone());
        }
        Value::String(s) if s.chars().all(|c| c.is_ascii_digit()) => {
            out.insert("uptimeS".into(), Value::String(s.clone()));
        }
        _ => return None,
    }
    Some(Value::Object(out))
}

fn allowlist_dish_status(status: &Value) -> Option<Value> {
    if !status.is_object() {
        return None;
    }
    let mut out = Map::new();
    if let Some(di) = allowlist_device_info(&status["deviceInfo"]) {
        out.insert("deviceInfo".into(), di);
    }
    if let Some(ds) = allowlist_device_state(&status["deviceState"]) {
        out.insert("deviceState".into(), ds);
    }
    if let Some(alerts) = allowlist_bool_map(
        &status["alerts"],
        &[
            "motorsStuck",
            "thermalThrottle",
            "thermalShutdown",
            "mastNotNearVertical",
            "unexpectedLocation",
            "slowEthernetSpeeds",
            "slowEthernetSpeeds100",
            "roaming",
            "installPending",
            "isHeating",
            "powerSupplyThermalThrottle",
            "isPowerSaveIdle",
            "dbfTelemStale",
            "lowMotorCurrent",
            "lowerSignalThanPredicted",
            "obstructionMapReset",
            "dishWaterDetected",
            "routerWaterDetected",
            "upsuRouterPortSlow",
            "noEthernetLink",
        ],
    ) {
        out.insert("alerts".into(), alerts);
    }
    if let Some(obs) = status.get("obstructionStats").filter(|v| v.is_object()) {
        let mut m = Map::new();
        copy_primitives(
            obs,
            &mut m,
            &[
                "currentlyObstructed",
                "fractionObstructed",
                "timeObstructed",
                "validS",
                "patchesValid",
                "avgProlongedObstructionDurationS",
                "avgProlongedObstructionIntervalS",
                "avgProlongedObstructionValid",
            ],
        );
        if !m.is_empty() {
            out.insert("obstructionStats".into(), Value::Object(m));
        }
    }
    if let Some(ready) = allowlist_bool_map(
        &status["readyStates"],
        &["cady", "scp", "l1l2", "xphy", "aap", "rf"],
    ) {
        out.insert("readyStates".into(), ready);
    }
    if let Some(gps) = status.get("gpsStats").filter(|v| v.is_object()) {
        let mut m = Map::new();
        copy_primitives(
            gps,
            &mut m,
            &["gpsValid", "gpsSats", "noSatsAfterTtff", "inhibitGps"],
        );
        copy_safe_strings(gps, &mut m, &["pntFilterConvergenceState"]);
        if !m.is_empty() {
            out.insert("gpsStats".into(), Value::Object(m));
        }
    }
    if let Some(sw) = status.get("softwareUpdateStats").filter(|v| v.is_object()) {
        let mut m = Map::new();
        copy_safe_strings(sw, &mut m, &["softwareUpdateState"]);
        copy_primitives(
            sw,
            &mut m,
            &["softwareUpdateProgress", "updateRequiresReboot"],
        );
        if !m.is_empty() {
            out.insert("softwareUpdateStats".into(), Value::Object(m));
        }
    }
    if let Some(al) = status.get("alignmentStats").filter(|v| v.is_object()) {
        let mut m = Map::new();
        copy_safe_strings(
            al,
            &mut m,
            &["hasActuators", "actuatorState", "attitudeEstimationState"],
        );
        copy_primitives(
            al,
            &mut m,
            &[
                "tiltAngleDeg",
                "boresightAzimuthDeg",
                "boresightElevationDeg",
                "desiredBoresightAzimuthDeg",
                "desiredBoresightElevationDeg",
                "attitudeUncertaintyDeg",
            ],
        );
        if !m.is_empty() {
            out.insert("alignmentStats".into(), Value::Object(m));
        }
    }
    copy_primitives(
        status,
        &mut out,
        &[
            "secondsToFirstNonemptySlot",
            "popPingDropRate",
            "downlinkThroughputBps",
            "uplinkThroughputBps",
            "popPingLatencyMs",
            "stowRequested",
            "boresightAzimuthDeg",
            "boresightElevationDeg",
            "ethSpeedMbps",
            "isSnrAboveNoiseFloor",
            "isSnrPersistentlyLow",
            "swupdateRebootReady",
            "hasSignedCals",
            "isCellDisabled",
            "secondsUntilSwupdateRebootPossible",
            "highPowerTestMode",
            "isMovingFastPersisted",
            "userDebugModeEnabled",
            "treatAsMetered",
        ],
    );
    copy_safe_strings(
        status,
        &mut out,
        &[
            "mobilityClass",
            "classOfService",
            "softwareUpdateState",
            "rebootReason",
            "hasActuators",
            "disablementCode",
            "dlBandwidthRestrictedReason",
            "ulBandwidthRestrictedReason",
        ],
    );
    (!out.is_empty()).then_some(Value::Object(out))
}

fn allowlist_router_status(status: &Value) -> Option<Value> {
    if !status.is_object() {
        return None;
    }
    let mut out = Map::new();
    // Explicitly omits `config` (`wifi.config`), `clients`, `ipv4WanAddress`, `ipv6WanAddresses`,
    // `dhcpServers`, `httpServer`, TLS certificates, `dishId`, and any string/bytes identifiers.
    if let Some(di) = allowlist_device_info(&status["deviceInfo"]) {
        out.insert("deviceInfo".into(), di);
    }
    if let Some(ds) = allowlist_device_state(&status["deviceState"]) {
        out.insert("deviceState".into(), ds);
    }
    if let Some(alerts) = allowlist_bool_map(
        &status["alerts"],
        &[
            "thermalThrottle",
            "installPending",
            "freshlyFused",
            "lanEthSlowLink10",
            "lanEthSlowLink100",
            "highCablePingDropRate",
            "wanEthPoorConnection",
            "meshTopologyChangingOften",
            "meshUnreliableBackhaul",
            "radiusMissingProcess",
            "ethSwitchError",
            "poeOnDishUnreachable",
            "poeFuseBlown",
            "poeRouterOvercurrent",
            "poeOffCurrentNominal",
            "poeVinOvervoltage",
            "poeVinUndervoltage",
            "sandboxDisabled",
            "onlyOverflightBlocked",
            "offlineNetworksDisabled",
            "wiredMeshNotUsingWanIface",
        ],
    ) {
        out.insert("alerts".into(), alerts);
    }
    copy_primitives(
        status,
        &mut out,
        &[
            "captivePortalEnabled",
            "hopsFromController",
            "pingDropRate",
            "pingDropRate5m",
            "pingLatencyMs",
            "dishPingDropRate",
            "dishPingDropRate5m",
            "dishPingLatencyMs",
            "popPingDropRate",
            "popPingDropRate5m",
            "popPingLatencyMs",
            "popIpv6PingDropRate",
            "popIpv6PingDropRate5m",
            "popIpv6PingLatencyMs",
            "isAviation",
            "isAviationConformed",
            "secsSinceLastPublicIpv4Change",
            "usingIndividualizedCalibration",
            "noWanLink",
        ],
    );
    copy_safe_strings(status, &mut out, &["dishDisablementCode"]);
    (!out.is_empty()).then_some(Value::Object(out))
}

/// Build the previewable, strictly allowlisted debug JSON snapshot from data already in memory.
pub fn build_debug_json(
    dish_status: &Value,
    dish_config: Option<&DishConfigState>,
    router_status: Option<&Value>,
    dish_alerts_active: &[String],
    client_count: Option<usize>,
) -> String {
    let mut root = Map::new();
    root.insert("app".into(), json!("Uplook"));
    root.insert("version".into(), json!(env!("CARGO_PKG_VERSION")));
    root.insert(
        "note".into(),
        json!("Only approved technical fields from memory are included. Login, account details, address, GPS, IDs, serial numbers, MAC/IP addresses, prefixes, ports, certificates, WiFi config, WiFi names, passwords, and device names are left out."),
    );

    if let Some(ds) = allowlist_dish_status(dish_status) {
        root.insert("dishStatus".into(), ds);
    }
    if let Some(cfg) = dish_config {
        root.insert(
            "dishConfig".into(),
            json!({
                "snowMeltMode": cfg.snow_melt_mode,
                "powerSaveMode": cfg.power_save_mode,
                "powerSaveStartMinutes": cfg.power_save_start_minutes,
                "powerSaveDurationMinutes": cfg.power_save_duration_minutes,
                "swupdateRebootHour": cfg.swupdate_reboot_hour,
                "swupdateThreeDayDeferralEnabled": cfg.swupdate_three_day_deferral_enabled,
            }),
        );
    }
    if let Some(rs) = router_status.and_then(allowlist_router_status) {
        root.insert("routerStatus".into(), rs);
    }
    let safe_alerts: Vec<&str> = dish_alerts_active
        .iter()
        .map(String::as_str)
        .filter(|s| is_safe_scalar_string(s))
        .collect();
    root.insert("activeDishAlerts".into(), json!(safe_alerts));
    if let Some(n) = client_count {
        root.insert("connectedDeviceCount".into(), json!(n));
    }

    serde_json::to_string_pretty(&Value::Object(root)).unwrap_or_else(|_| "{}".into())
}
