//! Completely offline demo mode covering every screen in Uplook with made-up data:
//! dish status, telemetry, obstructions, plan & billing cycles, router & mesh nodes,
//! connected devices with usage & speed charts, alerts, rules (device + group),
//! dish settings, router settings, and a sample speed test summary.
//! Contacts nothing on the network and stores temporary rules/prefs in a separate
//! temp folder so the user's real Uplook folder is never touched.

use crate::account::{MeshNodeInfo, Router, RouterConfigState};
use crate::insights::{Day, Glance};
use crate::speedtest::SpeedTestSummary;
use chrono::{Datelike, Duration as ChronoDuration, Utc};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use uplook_cloud::ServiceLine;
use uplook_core::client_rates::usage_key;
use uplook_core::client_totals::ClientTotal;
use uplook_core::data_meter::{MeterCycle, MeterRule};
use uplook_core::device_group::{DeviceGroup, GroupAllowance};
use uplook_core::schedule::{Schedule, ScheduleMode, ScheduleWindow};
use uplook_core::telemetry::{OutageEvent, Severity, TelemetrySample};
use uplook_recorder::Usage;
use uplook_recorder::dish_settings::{
    DishConfigState, local_to_utc_minutes, utc_offset_minutes_at,
};
use uplook_recorder::rules::{DishRules, PauseOwnership, RuleMeta, RulesFile};

pub const DEMO_DISH_ID: &str = "ut-demo-00000000";
pub const DEMO_DISH_NAME: &str = "Home Dish (Demo)";
pub const DEMO_ROUTER_ID: &str = "Router-DEMO0000";

pub struct DemoData {
    pub dish_id: String,
    pub dish_name: String,
    pub router_id: String,
    pub folder: PathBuf,
    pub plan: ServiceLine,
    pub router: Router,
    pub dish_config: DishConfigState,
    pub router_config: RouterConfigState,
    pub speedtest_summary: SpeedTestSummary,
    pub compared: (Vec<Glance>, Vec<Day>),
}

impl DemoData {
    pub fn build(now_ms: f64) -> Self {
        let folder = private_folder(now_ms);

        let router = build_router(now_ms);
        seed_demo_folder(&folder, &router.clients, now_ms);

        Self {
            dish_id: DEMO_DISH_ID.into(),
            dish_name: DEMO_DISH_NAME.into(),
            router_id: DEMO_ROUTER_ID.into(),
            folder,
            plan: build_service_line(),
            router,
            dish_config: build_dish_config(now_ms),
            router_config: build_router_config(),
            speedtest_summary: SpeedTestSummary::Done {
                completed_ms: now_ms - 42.0 * 60_000.0,
                down_typical: Some(218.4),
                up_typical: Some(24.6),
            },
            compared: build_compared(now_ms),
        }
    }
}

impl Drop for DemoData {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

/// A new folder only this user can open. Never one that is already there: the system's
/// temp folder can be shared, and somebody else may have put it there.
fn private_folder(now_ms: f64) -> PathBuf {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut make = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
    let name = format!("uplook-demo-{}-{}", std::process::id(), now_ms as u64);
    let mut at = 0_u32;
    loop {
        let folder = std::env::temp_dir().join(format!("{name}-{at}"));
        match make.create(&folder) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => at += 1,
            _ => return folder,
        }
    }
}

fn build_compared(now_ms: f64) -> (Vec<Glance>, Vec<Day>) {
    let home = Glance {
        id: DEMO_DISH_ID.into(),
        name: DEMO_DISH_NAME.into(),
        reported_ms: now_ms - 20_000.0,
        down_mbps: Some(42.3),
        up_mbps: Some(6.1),
        latency_ms: Some(27.0),
        ping_loss: Some(0.002),
        obstructed_pct: Some(0.06),
        signal: Some(0.96),
        uptime_s: Some(312_000.0),
        alerts: Some(0),
        ..Glance::default()
    };
    let travel = Glance {
        id: "ut-demo-travel".into(),
        name: "Travel Dish (Demo)".into(),
        reported_ms: now_ms - 40_000.0,
        down_mbps: Some(11.8),
        up_mbps: Some(2.4),
        latency_ms: Some(41.0),
        ping_loss: Some(0.021),
        obstructed_pct: Some(2.35),
        signal: Some(0.71),
        uptime_s: Some(9_400.0),
        alerts: Some(1),
        ..Glance::default()
    };
    let day = |dropouts, lost_s, gb| Day {
        recorded_s: 86_100.0,
        dropouts,
        lost_s,
        gb,
    };
    (
        vec![home, travel],
        vec![day(2, 9.0, 18.6), day(31, 214.0, 4.2)],
    )
}

fn build_service_line() -> ServiceLine {
    let today = Utc::now().date_naive();
    let cur_start = today
        .with_day(1)
        .unwrap_or(today - ChronoDuration::days(15));
    let cur_end = today + ChronoDuration::days(14);
    let prev_start = cur_start - ChronoDuration::days(30);
    let prev_end = cur_start - ChronoDuration::days(1);

    let days_so_far = (today - cur_start).num_days().clamp(1, 31) as usize;
    let cur_daily: Vec<Value> = (0..days_so_far)
        .map(|i| {
            let base = 14.0 + ((i * 7) % 19) as f64 + ((i % 3) as f64) * 3.5;
            json!([base.round(), 1.8 + (i % 4) as f64 * 0.4])
        })
        .collect();
    let cur_total: f64 = cur_daily
        .iter()
        .filter_map(|v| v.as_array())
        .flatten()
        .filter_map(Value::as_f64)
        .sum();

    let prev_daily: Vec<Value> = (0..30)
        .map(|i| {
            let base = 16.0 + ((i * 5) % 21) as f64;
            json!([base.round(), 2.0 + (i % 3) as f64 * 0.6])
        })
        .collect();
    let prev_total: f64 = prev_daily
        .iter()
        .filter_map(|v| v.as_array())
        .flatten()
        .filter_map(Value::as_f64)
        .sum();

    ServiceLine {
        plan: json!({
            "serviceLineNumber": "SL-000000-00000-00",
            "accountReferenceId": "ACC-DEMO-00000",
            "displayName": "Home Dish (Demo)",
            "subscription": {
                "productDescription": "Residential Unlimited (Demo)",
                "active": true,
                "startDate": "2024-06-15T00:00:00Z"
            },
            "serviceAddress": {
                "formattedAddress": "123 Example Meadow Rd, Sampletown, US",
                "geoLocation": {
                    "latitude": 45.5231,
                    "longitude": -122.6765
                }
            }
        }),
        usage: json!({
            "servicePlan": {
                "usageLimitGB": 100000
            },
            "billingCyclesAnnotated": [
                {
                    "startDate": prev_start.to_string(),
                    "endDate": prev_end.to_string(),
                    "totalAmountGB": prev_total.round(),
                    "dailyData": prev_daily
                },
                {
                    "startDate": cur_start.to_string(),
                    "endDate": cur_end.to_string(),
                    "totalAmountGB": cur_total.round(),
                    "dailyData": cur_daily
                }
            ]
        }),
    }
}

#[allow(clippy::too_many_arguments)]
fn demo_client(
    id: u64,
    name: &str,
    mac: &str,
    ip: &str,
    iface: &str,
    signal_dbm: f64,
    rx_mbps: f64,
    tx_mbps: f64,
    blocked: bool,
) -> Value {
    let mut obj = json!({
        "clientId": id,
        "name": name,
        "macAddress": mac,
        "ipAddress": ip,
        "iface": iface,
        "role": "CLIENT",
        "signalStrength": signal_dbm,
        "rxStats": {
            "throughputMbpsLast15sAvg": rx_mbps,
            "bytes": (rx_mbps * 125_000_000.0) as u64
        },
        "txStats": {
            "throughputMbpsLast15sAvg": tx_mbps,
            "bytes": (tx_mbps * 60_000_000.0) as u64
        }
    });
    if blocked {
        obj["blocked"] = Value::Bool(true);
    }
    obj
}

fn build_router(now_ms: f64) -> Router {
    let host_label = if cfg!(target_os = "macos") {
        "This Mac (Demo)"
    } else if cfg!(windows) {
        "This PC (Demo)"
    } else {
        "This Computer (Demo)"
    };
    let clients = vec![
        demo_client(
            101,
            host_label,
            "A4:83:E7:10:00:01",
            "192.168.1.42",
            "WIFI_5GHZ",
            -49.0,
            18.4,
            3.2,
            false,
        ),
        demo_client(
            102,
            "Living Room TV",
            "B8:27:EB:20:00:02",
            "192.168.1.55",
            "ETH",
            0.0,
            28.7,
            1.1,
            false,
        ),
        demo_client(
            103,
            "Maya's Tablet",
            "D0:81:7A:30:00:03",
            "192.168.1.68",
            "WIFI_5GHZ",
            -58.0,
            6.5,
            0.8,
            false,
        ),
        demo_client(
            104,
            "Game Console",
            "00:1A:7D:40:00:04",
            "192.168.1.73",
            "WIFI_5GHZ",
            -63.0,
            0.0,
            0.0,
            true,
        ),
        demo_client(
            105,
            "Kitchen Speaker",
            "F4:F5:D8:50:00:05",
            "192.168.1.81",
            "WIFI_2GHZ",
            -61.0,
            0.4,
            0.1,
            false,
        ),
        demo_client(
            106,
            "Guest Phone",
            "3C:22:FB:60:00:06",
            "192.168.1.94",
            "WIFI_5GHZ",
            -71.0,
            2.1,
            0.3,
            false,
        ),
        json!({
            "clientId": 201,
            "name": "Living Room Mesh",
            "macAddress": "74:24:9F:AA:00:01",
            "role": "MESH_NODE",
            "iface": "WIFI_5GHZ",
            "signalStrength": -54.0
        }),
        json!({
            "clientId": 202,
            "name": "Garage Mesh",
            "macAddress": "74:24:9F:AA:00:02",
            "role": "MESH_NODE",
            "iface": "WIFI_5GHZ",
            "signalStrength": -69.0
        }),
    ];

    let month_start_ms = now_ms - 12.0 * 86_400_000.0;
    let totals_gb = [
        (101u64, 48.2_f64, 9.4_f64),
        (102, 162.5, 4.1),
        (103, 9.8, 1.1),
        (104, 15.6, 0.9),
        (105, 3.2, 0.4),
        (106, 6.4, 0.7),
    ];
    let devices: Vec<ClientTotal> = clients
        .iter()
        .filter_map(|c| {
            let cid = c["clientId"].as_u64()?;
            let (_, rx_gb, tx_gb) = totals_gb.iter().find(|(id, _, _)| *id == cid)?;
            Some(ClientTotal {
                client_id: Some(cid),
                mac_address: c["macAddress"].as_str()?.to_owned(),
                name: c["name"].as_str().map(str::to_owned),
                ip_address: c["ipAddress"].as_str().map(str::to_owned),
                rx_bytes: rx_gb * 1e9,
                tx_bytes: tx_gb * 1e9,
                since_ms: month_start_ms,
                last_seen_ms: now_ms,
                months: None,
            })
        })
        .collect();

    let mut speeds = HashMap::new();
    for (idx, c) in clients.iter().enumerate() {
        if c["role"].as_str() != Some("CLIENT") {
            continue;
        }
        let k = usage_key(c["clientId"].as_u64(), c["macAddress"].as_str());
        let base_rx = uplook_core::client_rates::throughput_mbps(&c["rxStats"]);
        let base_tx = uplook_core::client_rates::throughput_mbps(&c["txStats"]);
        let series: Vec<TelemetrySample> = (0..18)
            .map(|step| {
                let wave = (((step + idx * 3) as f64) * 0.7).sin() * 0.25 + 1.0;
                TelemetrySample {
                    timestamp_ms: now_ms - ((17 - step) as f64) * 15_000.0,
                    latency_ms: Some(26.0),
                    drop_rate: 0.0,
                    downlink_bps: (base_rx * wave * 1e6).max(0.0),
                    uplink_bps: (base_tx * wave * 1e6).max(0.0),
                    power_w: 0.0,
                    router_latency_ms: None,
                    router_ping_success_percent: None,
                }
            })
            .collect();
        speeds.insert(k, series);
    }

    let events = vec![
        OutageEvent {
            start_ms: now_ms - 6.0 * 3_600_000.0,
            duration_ms: 12_000.0,
            cause: "WIFI_REBOOT".into(),
            severity: Severity::Advisory,
            band_switch: None,
        },
        OutageEvent {
            start_ms: now_ms - 2.0 * 3_600_000.0,
            duration_ms: 4_000.0,
            cause: "OBSTRUCTED".into(),
            severity: Severity::Warning,
            band_switch: None,
        },
    ];

    Router {
        status: json!({
            "deviceInfo": {
                "id": DEMO_ROUTER_ID,
                "softwareVersion": "2026.12.0.mr99999-demo",
                "hardwareVersion": "v3",
                "countryCode": "US",
                "utcOffsetS": -28800
            },
            "deviceState": {
                "uptimeS": 412800
            },
            "alerts": {
                "isOutOfDate": false
            },
            "clients": clients,
        }),
        status_read_ms: Some(now_ms),
        radios: json!({
            "band2G": { "temperatureC": 44.0 },
            "band5G": { "temperatureC": 48.0 }
        }),
        radios_problem: None,
        clients,
        clients_from_status: false,
        clients_diag: "Demo mode: 6 sample devices, 2 mesh nodes".into(),
        events: Some(events),
        usage: Usage {
            devices,
            since_ms: Some(month_start_ms),
        },
        speeds,
        read_ms: Some(now_ms),
        problem: None,
    }
}

fn build_dish_config(now_ms: f64) -> DishConfigState {
    let offset = utc_offset_minutes_at(now_ms as i64);
    let start_utc = local_to_utc_minutes(60, offset); // 01:00 local
    DishConfigState {
        snow_melt_mode: "AUTO".into(),
        power_save_mode: true,
        power_save_start_minutes: start_utc,
        power_save_duration_minutes: 300, // 5 h (01:00–06:00 local)
        swupdate_reboot_hour: 3,          // Overnight (12 AM to 6 AM)
        swupdate_three_day_deferral_enabled: false,
    }
}

fn build_router_config() -> RouterConfigState {
    let mut mesh_configs = Map::new();
    mesh_configs.insert(
        "mesh-living".into(),
        json!({ "displayName": "Living Room Mesh", "auth": "AUTH_TRUSTED" }),
    );
    mesh_configs.insert(
        "mesh-garage".into(),
        json!({ "displayName": "Garage Mesh", "auth": "AUTH_UNKNOWN" }),
    );
    let networks = vec![
        json!({
            "domain": "lan",
            "ipv4": "192.168.1.1/24",
            "vlan": 100,
            "basicServiceSets": [
                {
                    "band": "RF_2GHZ",
                    "ssid": "Starlink Home",
                    "authWpa2": { "password": "••••••••" }
                },
                {
                    "band": "RF_5GHZ",
                    "ssid": "Starlink Home",
                    "authWpa2": { "password": "••••••••" }
                }
            ]
        }),
        json!({
            "domain": "lan1",
            "ipv4": "192.168.2.1/24",
            "vlan": 200,
            "guest": true,
            "basicServiceSets": [
                {
                    "band": "RF_2GHZ",
                    "ssid": "Starlink Guest",
                    "authWpa2": { "password": "••••••••" }
                },
                {
                    "band": "RF_5GHZ",
                    "ssid": "Starlink Guest",
                    "authWpa2": { "password": "••••••••" }
                }
            ]
        }),
    ];
    RouterConfigState {
        country_code: Some("US".into()),
        nameservers: vec!["1.1.1.1".into(), "9.9.9.9".into()],
        mesh_configs: Some(mesh_configs),
        mesh_nodes: vec![
            MeshNodeInfo {
                id: "mesh-living".into(),
                display_name: "Living Room Mesh".into(),
                auth_label: "Trusted".into(),
            },
            MeshNodeInfo {
                id: "mesh-garage".into(),
                display_name: "Garage Mesh".into(),
                auth_label: "Pending / Untrusted".into(),
            },
        ],
        networks: Some(networks),
        bypass_mode: false,
    }
}

fn seed_demo_folder(folder: &Path, clients: &[Value], now_ms: f64) {
    let key_for = |id: u64| -> String {
        clients
            .iter()
            .find(|c| c["clientId"].as_u64() == Some(id))
            .map(|c| usage_key(c["clientId"].as_u64(), c["macAddress"].as_str()))
            .unwrap_or_default()
    };

    let mac_key = key_for(101);
    let tv_key = key_for(102);
    let tablet_key = key_for(103);
    let console_key = key_for(104);
    let guest_key = key_for(106);

    let prefs = json!({
        "dishes": {
            DEMO_DISH_ID: {
                "hostClientKey": mac_key,
                "joined": []
            }
        }
    });
    let _ = fs::write(
        folder.join("device-prefs.json"),
        serde_json::to_vec_pretty(&prefs).unwrap_or_default(),
    );

    let period_start = now_ms - 8.0 * 3_600_000.0;
    let period_end = period_start + 86_400_000.0;
    let group_id = "group-demo-kids".to_owned();

    let group = DeviceGroup {
        group_id: group_id.clone(),
        name: "Kids' Devices".into(),
        member_keys: vec![tablet_key.clone(), console_key.clone()],
        allocation_bytes: 15.0 * 1e9,
        auto_pause: true,
        cycle: MeterCycle::Daily,
        mode: GroupAllowance::Pooled,
        countdown_ms: None,
        schedule: None,
        updated_ms: now_ms - 3_600_000.0,
        created_ms: now_ms - 5.0 * 86_400_000.0,
    };

    let mut meta = BTreeMap::new();
    meta.insert(
        tablet_key.clone(),
        RuleMeta {
            label: "Maya's Tablet".into(),
            client_id: Some(103),
            mac_address: Some("D0:81:7A:30:00:03".into()),
            enabled: true,
            snoozed_until_ms: None,
        },
    );
    meta.insert(
        console_key.clone(),
        RuleMeta {
            label: "Game Console".into(),
            client_id: Some(104),
            mac_address: Some("00:1A:7D:40:00:04".into()),
            enabled: true,
            snoozed_until_ms: None,
        },
    );
    meta.insert(
        tv_key.clone(),
        RuleMeta {
            label: "Living Room TV".into(),
            client_id: Some(102),
            mac_address: Some("B8:27:EB:20:00:02".into()),
            enabled: true,
            snoozed_until_ms: None,
        },
    );
    meta.insert(
        guest_key.clone(),
        RuleMeta {
            label: "Guest Phone".into(),
            client_id: Some(106),
            mac_address: Some("3C:22:FB:60:00:06".into()),
            enabled: true,
            snoozed_until_ms: None,
        },
    );

    let mut ownership = BTreeMap::new();
    ownership.insert(
        console_key.clone(),
        PauseOwnership {
            rule_paused: true,
            list_confirmed: true,
            ..PauseOwnership::default()
        },
    );

    let rules = vec![
        MeterRule {
            client_key: tablet_key,
            allocation_bytes: 15.0 * 1e9,
            auto_pause: true,
            cycle: MeterCycle::Daily,
            anchor_rx: 0.0,
            anchor_tx: 0.0,
            observed_rx: 7.4 * 1e9,
            observed_tx: 0.8 * 1e9,
            period_start_ms: period_start,
            period_end_ms: period_end,
            acted_this_cycle: false,
            reached_at_ms: None,
            updated_ms: Some(now_ms - 600_000.0),
            created_ms: now_ms - 5.0 * 86_400_000.0,
            group_id: Some(group_id.clone()),
            shared_allowance: Some(true),
            countdown_ms: None,
            countdown_start_ms: None,
            countdown_acted: None,
            schedule: None,
            window_end_ms: None,
            window_blocked: None,
            window_acted: None,
        },
        MeterRule {
            client_key: console_key,
            allocation_bytes: 15.0 * 1e9,
            auto_pause: true,
            cycle: MeterCycle::Daily,
            anchor_rx: 0.0,
            anchor_tx: 0.0,
            observed_rx: 8.1 * 1e9,
            observed_tx: 0.6 * 1e9,
            period_start_ms: period_start,
            period_end_ms: period_end,
            acted_this_cycle: true,
            reached_at_ms: Some(now_ms - 1_800_000.0),
            updated_ms: Some(now_ms - 1_800_000.0),
            created_ms: now_ms - 5.0 * 86_400_000.0,
            group_id: Some(group_id),
            shared_allowance: Some(true),
            countdown_ms: None,
            countdown_start_ms: None,
            countdown_acted: None,
            schedule: None,
            window_end_ms: None,
            window_blocked: None,
            window_acted: None,
        },
        MeterRule {
            client_key: tv_key,
            allocation_bytes: 0.0,
            auto_pause: true,
            cycle: MeterCycle::Daily,
            anchor_rx: 0.0,
            anchor_tx: 0.0,
            observed_rx: 0.0,
            observed_tx: 0.0,
            period_start_ms: period_start,
            period_end_ms: period_end,
            acted_this_cycle: false,
            reached_at_ms: None,
            updated_ms: Some(now_ms - 86_400_000.0),
            created_ms: now_ms - 10.0 * 86_400_000.0,
            group_id: None,
            shared_allowance: None,
            countdown_ms: None,
            countdown_start_ms: None,
            countdown_acted: None,
            schedule: Some(Schedule {
                mode: ScheduleMode::Block,
                windows: vec![ScheduleWindow {
                    weekdays: vec![0, 1, 2, 3, 4],
                    start_minute: 23 * 60,
                    end_minute: 6 * 60,
                    from_date: None,
                    to_date: None,
                }],
            }),
            window_end_ms: None,
            window_blocked: None,
            window_acted: None,
        },
        MeterRule {
            client_key: guest_key,
            allocation_bytes: 0.0,
            auto_pause: true,
            cycle: MeterCycle::Once,
            anchor_rx: 0.0,
            anchor_tx: 0.0,
            observed_rx: 0.0,
            observed_tx: 0.0,
            period_start_ms: now_ms - 35.0 * 60_000.0,
            period_end_ms: f64::INFINITY,
            acted_this_cycle: false,
            reached_at_ms: None,
            updated_ms: Some(now_ms - 35.0 * 60_000.0),
            created_ms: now_ms - 35.0 * 60_000.0,
            group_id: None,
            shared_allowance: None,
            countdown_ms: Some(2.0 * 3_600_000.0),
            countdown_start_ms: Some(now_ms - 35.0 * 60_000.0),
            countdown_acted: Some(false),
            schedule: None,
            window_end_ms: None,
            window_blocked: None,
            window_acted: None,
        },
    ];

    let dish_rules = DishRules {
        rules,
        meta,
        groups: vec![group],
        ownership,
        chosen_host_key: Some(mac_key),
        router_id: Some(DEMO_ROUTER_ID.into()),
        last_eval_ms: Some(now_ms - 60_000.0),
        last_reported_ms: Some(now_ms - 30_000.0),
        last_clients: clients.to_vec(),
        ..DishRules::default()
    };

    let mut dishes = BTreeMap::new();
    dishes.insert(DEMO_DISH_ID.to_owned(), dish_rules);
    let file = RulesFile { dishes };
    let _ = fs::write(
        folder.join("rules.json"),
        serde_json::to_vec_pretty(&file).unwrap_or_default(),
    );

    if let Ok(store) = uplook_recorder::Store::open(folder) {
        let step_ms = 5.0 * 60_000.0;
        let steps = 72usize; // 6 hours of 5-minute readings
        let seeded_devices = [
            (key_for(101), 14.0, 3.2, 0.0_f64),
            (key_for(102), 26.0, 1.4, 1.1_f64),
            (key_for(103), 8.5, 1.8, 2.3_f64),
            (key_for(104), 3.0, 0.9, 3.5_f64),
            (key_for(106), 6.2, 1.1, 4.7_f64),
        ];
        for i in 0..steps {
            let at_ms = now_ms - (steps - 1 - i) as f64 * step_ms;
            let t = i as f64 * 0.25;
            let rows: Vec<(String, f64, f64)> = seeded_devices
                .iter()
                .filter(|(k, _, _, _)| !k.is_empty())
                .map(|(k, base_d, base_u, phase)| {
                    let wave = (t + phase).sin() * 0.45 + 1.0;
                    let burst = if (i + (*phase * 5.0) as usize).is_multiple_of(13) {
                        2.1
                    } else {
                        1.0
                    };
                    (k.clone(), base_d * wave * burst, base_u * wave)
                })
                .collect();
            let _ = store.add_client_speeds(DEMO_DISH_ID, at_ms, &rows);
        }

        // Seed energy & battery preferences for Activity cost estimates and Dish runtime.
        let mut energy_prefs = uplook_recorder::energy_prefs::EnergyPrefsFile::default();
        energy_prefs.dishes.insert(
            DEMO_DISH_ID.to_owned(),
            uplook_recorder::energy_prefs::DishEnergyPrefs {
                rate_per_kwh: Some(0.16),
                currency: Some("$".into()),
                battery_wh: Some(1024.0),
            },
        );
        let _ = fs::write(
            folder.join("energy-prefs.json"),
            serde_json::to_vec_pretty(&energy_prefs).unwrap_or_default(),
        );

        // Seed firmware timeline (dish updated 4 days ago so before/after comparison + chart markers show).
        let day_ms = 86_400_000.0;
        let _ = store.add_firmware_entry(
            DEMO_DISH_ID,
            "dish",
            "2026.12.01.mr80123",
            (now_ms - 9.0 * day_ms) as i64,
            (now_ms - 4.0 * day_ms) as i64,
        );
        let _ = store.add_firmware_entry(
            DEMO_DISH_ID,
            "dish",
            "2026.12.18.mr80456",
            (now_ms - 4.0 * day_ms) as i64,
            now_ms as i64,
        );
        let _ = store.add_firmware_entry(
            DEMO_DISH_ID,
            "router",
            "2026.12.10.mr99012",
            (now_ms - 8.0 * day_ms) as i64,
            now_ms as i64,
        );

        // Seed 10 days of hourly-spaced 60s minute buckets (lightweight, realistic Activity + before/after + health report).
        let now_sec = (now_ms / 1000.0) as i64;
        let hour_sec = 3600_i64;
        let mut before_bins = [0.0_f64; uplook_core::latency_buckets::BIN_COUNT];
        before_bins[2] = 60.0; // 20-30 ms
        before_bins[3] = 20.0; // 30-40 ms
        before_bins[4] = 5.0; // 40-50 ms
        let lat_before = serde_json::to_string(&uplook_core::latency_buckets::LatencyTotals {
            samples: 85.0,
            dish: uplook_core::latency_buckets::LatencyStats {
                count: 85.0,
                sum_ms: 85.0 * 32.0,
                sum_sq_ms: 85.0 * 32.0 * 32.0,
                min_ms: Some(21.0),
                max_ms: Some(49.0),
                bins: before_bins,
            },
            ..Default::default()
        })
        .unwrap_or_default();
        let mut after_bins = [0.0_f64; uplook_core::latency_buckets::BIN_COUNT];
        after_bins[2] = 65.0; // 20-30 ms
        after_bins[3] = 18.0; // 30-40 ms
        after_bins[4] = 2.0; // 40-50 ms
        let lat_after = serde_json::to_string(&uplook_core::latency_buckets::LatencyTotals {
            samples: 85.0,
            dish: uplook_core::latency_buckets::LatencyStats {
                count: 85.0,
                sum_ms: 85.0 * 26.0,
                sum_sq_ms: 85.0 * 26.0 * 26.0,
                min_ms: Some(18.0),
                max_ms: Some(42.0),
                bins: after_bins,
            },
            ..Default::default()
        })
        .unwrap_or_default();
        for h_back in (0..240_i64).rev() {
            let min_sec = ((now_sec - h_back * hour_sec) / 60) * 60;
            let after_update = h_back < 96;
            let wave = ((h_back as f64) * 0.35).sin();
            let watt_s = (if after_update { 46.0 } else { 51.0 } + wave * 4.0) * 3600.0;
            let down_bits = (1.1 + 0.55 * (wave + 1.0)) * 8.0e9 / 24.0;
            let up_bits = (0.18 + 0.08 * (wave + 1.0)) * 8.0e9 / 24.0;
            let lat_json = if after_update {
                &lat_after
            } else {
                &lat_before
            };
            let _ = store.add_history_minute(
                DEMO_DISH_ID,
                min_sec,
                watt_s,
                3600.0,
                Some(down_bits),
                Some(up_bits),
                lat_json,
            );
        }

        // Seed sample outage and sleep events (dropouts aligned to seeded hourly minute buckets).
        let base_sec = (now_sec / 60) * 60;
        let sample_events = [
            OutageEvent {
                cause: "OBSTRUCTED".into(),
                start_ms: (base_sec - 149 * hour_sec) as f64 * 1000.0,
                duration_ms: 42_000.0,
                severity: Severity::Warning,
                band_switch: None,
            },
            OutageEvent {
                cause: "NO_SATS".into(),
                start_ms: (base_sec - 122 * hour_sec) as f64 * 1000.0,
                duration_ms: 19_000.0,
                severity: Severity::Warning,
                band_switch: None,
            },
            OutageEvent {
                cause: "SLEEPING".into(),
                start_ms: now_ms - 2.3 * day_ms,
                duration_ms: 6.0 * 3_600_000.0,
                severity: Severity::Advisory,
                band_switch: None,
            },
            OutageEvent {
                cause: "OBSTRUCTED".into(),
                start_ms: (base_sec - 34 * hour_sec) as f64 * 1000.0,
                duration_ms: 18_000.0,
                severity: Severity::Advisory,
                band_switch: None,
            },
        ];
        for ev in &sample_events {
            let _ = store.add_history_event(DEMO_DISH_ID, ev);
        }

        // Seed sample speed tests before and after the firmware update.
        for (days_ago, down, up) in [
            (7.5, 178.0, 19.5),
            (5.2, 186.0, 20.8),
            (3.1, 214.0, 24.1),
            (1.2, 226.5, 25.4),
        ] {
            let _ = store.add_speed_test(
                DEMO_DISH_ID,
                &uplook_recorder::SpeedTestResult {
                    at_ms: now_ms - days_ago * day_ms,
                    down_mbps: Some(down),
                    up_mbps: Some(up),
                },
            );
        }

        // Seed 14 days of per-device daily usage for demo devices.
        let today = chrono::Local::now().date_naive();
        let cutoff_day = (today - chrono::Days::new(35))
            .format("%Y-%m-%d")
            .to_string();
        for back in (0..14_u64).rev() {
            let day = (today - chrono::Days::new(back))
                .format("%Y-%m-%d")
                .to_string();
            let f = 0.75 + ((back as f64) * 0.6).sin().abs() * 0.8;
            let deltas = vec![
                (key_for(101), 4.2e9 * f, 0.9e9 * f),
                (key_for(102), 11.8e9 * f, 0.6e9 * f),
                (key_for(103), 3.6e9 * f, 0.5e9 * f),
                (key_for(104), 5.4e9 * f, 0.4e9 * f),
                (key_for(106), 1.9e9 * f, 0.3e9 * f),
            ];
            let _ = store.add_client_daily_deltas(DEMO_DISH_ID, &day, &cutoff_day, &deltas);
        }

        // Seed sample rule log entries for the demo Game Console.
        let console_ck = key_for(104);
        let _ = store.add_rule_log(
            DEMO_DISH_ID,
            &console_ck,
            now_ms - 1_800_000.0,
            "paused",
            "Daily group limit reached (15 GB)",
        );
        let _ = store.add_rule_log(
            DEMO_DISH_ID,
            &console_ck,
            now_ms - 21.0 * 3_600_000.0,
            "released",
            "Unpaused after daily reset",
        );
        let _ = store.add_rule_log(
            DEMO_DISH_ID,
            &console_ck,
            now_ms - 26.0 * 3_600_000.0,
            "resumed",
            "Rule resumed by you",
        );
        let _ = store.add_rule_log(
            DEMO_DISH_ID,
            &console_ck,
            now_ms - 27.0 * 3_600_000.0,
            "snoozed",
            "Snoozed for 1 hour",
        );
    }
}
