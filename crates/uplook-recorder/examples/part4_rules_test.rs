//! Integration harness that exercises Part 4 rules against a live `tools/fake-starlink.py`
//! server (no unit-test suite). Invoked by `tools/test-part4-rules.py`.

use serde_json::{Value, json};
use std::path::PathBuf;
use uplook_cloud::{Account, Session};
use uplook_core::data_meter::{MeterCycle, MeterRuleTerms};
use uplook_core::device_group::GroupAllowance;
use uplook_core::host_identity::HostNetworkIdentity;
use uplook_core::schedule::{Schedule, ScheduleMode, ScheduleWindow};
use uplook_recorder::host::DevicePrefs;
use uplook_recorder::rules::{
    MAX_PAUSE_ATTEMPTS, PAUSE_RETRY_MS, PAUSE_STOPPED_MESSAGE, RELEASE_FAST_RETRY_MS,
    RELEASE_SLOW_RETRY_MS, any_rule_due, check_host_for_pause, countdown_explanation, delete_rule,
    evaluate_and_apply_dish, format_schedule_summary, load_rules, note_manual_pause,
    paused_by_rules, release_devices_now, restart_group, set_group_enabled, set_rule_enabled,
    update_rules, upsert_device_rule, upsert_group_rule, would_pause_immediately,
};

const DISH: &str = "ut00000000-00000000-00000000";
const ROUTER: &str = "Router-010000000000000000000001";

fn fake_account(port: u16) -> Account {
    let session = Session::new(vec![("Starlink.Com.Sso".into(), "fake-local".into())]);
    Account::against_local(session, port)
}

fn live_clients() -> Vec<Value> {
    // Match real protobuf JSON: `blocked` is omitted when false.
    vec![
        json!({
            "clientId": 101,
            "macAddress": "aa:bb:cc:00:01:01",
            "ipAddress": "192.168.1.10",
            "givenName": "Desk Laptop",
            "role": "CLIENT",
            "rxStats": { "bytes": 1_000_000 },
            "txStats": { "bytes": 200_000 },
        }),
        json!({
            "clientId": 102,
            "macAddress": "aa:bb:cc:00:01:02",
            "ipAddress": "192.168.1.11",
            "givenName": "Porch Lamp",
            "role": "CLIENT",
            "rxStats": { "bytes": 500_000 },
            "txStats": { "bytes": 100_000 },
        }),
    ]
}

fn known_host() -> HostNetworkIdentity {
    HostNetworkIdentity {
        mac_addresses: vec![],
        ip_addresses: vec!["192.168.1.10".into()],
        client_id: None,
    }
}

fn always_block_schedule() -> Schedule {
    Schedule {
        mode: ScheduleMode::Block,
        windows: vec![ScheduleWindow {
            weekdays: vec![0, 1, 2, 3, 4, 5, 6],
            start_minute: 0,
            end_minute: 1440,
            from_date: None,
            to_date: None,
        }],
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: part4_rules_test <case> <port> <temp_dir>");
        std::process::exit(2);
    }
    let case = args[1].as_str();
    let port: u16 = args[2].parse().expect("numeric port");
    let folder = PathBuf::from(&args[3]);
    let mut account = fake_account(port);
    let clients = live_clients();
    let host = known_host();
    let t0 = 1_766_600_000_000.0;

    match case {
        "pause-stops-after-3" => {
            upsert_device_rule(
                &folder,
                DISH,
                Some(ROUTER),
                "102",
                Some(102),
                "Porch Lamp",
                Some("aa:bb:cc:00:01:02"),
                0.0,
                true,
                MeterCycle::Daily,
                None,
                Some(always_block_schedule()),
                true,
                0.0,
                0.0,
                t0,
            )
            .unwrap();
            for i in 0..4u32 {
                let now = t0 + f64::from(i) * 10.0 * 60_000.0;
                evaluate_and_apply_dish(
                    &mut account,
                    None,
                    &folder,
                    DISH,
                    ROUTER,
                    Some(&clients),
                    now,
                    Some(&host),
                    false,
                );
            }
            let own = load_rules(&folder).dishes[DISH].ownership["102"].clone();
            assert_eq!(own.pause_attempts, MAX_PAUSE_ATTEMPTS);
            assert_eq!(own.last_error.as_deref(), Some(PAUSE_STOPPED_MESSAGE));
            assert!(own.notified_pause_stopped);
            assert!(own.next_retry_ms.is_none());
            println!("pass: pause-stops-after-3");
        }
        "release-retries-forever" => {
            update_rules(&folder, |f| {
                let d = f.dishes.entry(DISH.into()).or_default();
                d.router_id = Some(ROUTER.into());
                d.last_clients = clients.clone();
                let own = d.ownership.entry("102".into()).or_default();
                own.client_key = "102".into();
                own.client_id = Some(102);
                own.label = "Porch Lamp".into();
                own.mac_address = Some("aa:bb:cc:00:01:02".into());
                own.rule_paused = true;
                own.rule_keys = vec!["device:102".into()];
            })
            .unwrap();
            let mut now = t0;
            for attempt in 1..=4u32 {
                evaluate_and_apply_dish(
                    &mut account,
                    None,
                    &folder,
                    DISH,
                    ROUTER,
                    Some(&clients),
                    now,
                    Some(&host),
                    false,
                );
                let own = load_rules(&folder).dishes[DISH].ownership["102"].clone();
                assert_eq!(own.release_attempts, attempt);
                assert!(own.still_paused, "must stay still_paused");
                assert!(own.notified_release_stuck, "must notify once");
                let expected_delay = if attempt <= 3 {
                    RELEASE_FAST_RETRY_MS
                } else {
                    RELEASE_SLOW_RETRY_MS
                };
                let got_delay = own.next_retry_ms.expect("next_retry_ms must be set") - now;
                assert!(
                    (got_delay - expected_delay).abs() < 1.0,
                    "attempt {attempt}: expected delay {expected_delay}, got {got_delay}"
                );
                now += expected_delay;
            }
            println!("pass: release-retries-forever");
        }
        "release-reads-real-state-first" => {
            update_rules(&folder, |f| {
                let d = f.dishes.entry(DISH.into()).or_default();
                d.router_id = Some(ROUTER.into());
                d.last_clients = clients.clone();
                let own = d.ownership.entry("102".into()).or_default();
                own.client_key = "102".into();
                own.client_id = Some(102);
                own.label = "Porch Lamp".into();
                own.rule_paused = true;
                own.still_paused = true;
            })
            .unwrap();
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                Some(&clients),
                t0,
                Some(&host),
                false,
            );
            let own = load_rules(&folder).dishes[DISH].ownership["102"].clone();
            assert!(!own.rule_paused && !own.still_paused);
            assert_eq!(own.release_attempts, 0);
            println!("pass: release-reads-real-state-first");
        }
        "missing-list-during-release" => {
            // Item 3: missing/empty clientConfigs must NOT mark a rule-paused device as released!
            update_rules(&folder, |f| {
                let d = f.dishes.entry(DISH.into()).or_default();
                d.router_id = Some(ROUTER.into());
                d.last_clients = clients.clone();
                let own = d.ownership.entry("102".into()).or_default();
                own.client_key = "102".into();
                own.client_id = Some(102);
                own.label = "Porch Lamp".into();
                own.rule_paused = true;
            })
            .unwrap();
            // Seed a saved config so empty list is definitely incomplete.
            let mut saved = uplook_cloud::SavedRouterConfigs::load(Some(folder.clone()));
            saved.update(
                ROUTER,
                &[json!({"clientId": 102, "macAddress": "AA:BB:CC:00:00:02", "givenName": "Porch Lamp"})],
                false,
            );
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                Some(&clients),
                t0,
                Some(&host),
                false,
            );
            let own = load_rules(&folder).dishes[DISH].ownership["102"].clone();
            assert!(
                own.still_paused && own.rule_paused,
                "missing/empty list must keep Still paused"
            );
            assert_eq!(own.release_attempts, 1);
            assert!(own.notified_release_stuck);
            println!("pass: missing-list-during-release");
        }
        "unreachable-no-count" => {
            upsert_device_rule(
                &folder,
                DISH,
                Some(ROUTER),
                "102",
                Some(102),
                "Porch Lamp",
                Some("aa:bb:cc:00:01:02"),
                0.0,
                true,
                MeterCycle::Daily,
                None,
                Some(always_block_schedule()),
                true,
                0.0,
                0.0,
                t0,
            )
            .unwrap();
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                Some(&clients),
                t0,
                Some(&host),
                false,
            );
            let own = load_rules(&folder).dishes[DISH].ownership["102"].clone();
            assert_eq!(
                own.pause_attempts, 0,
                "unreachable must not count as failed pause"
            );
            update_rules(&folder, |f| {
                let d = f.dishes.entry(DISH.into()).or_default();
                d.rules.clear();
                let o = d.ownership.entry("102".into()).or_default();
                o.rule_paused = true;
                o.client_id = Some(102);
                o.next_retry_ms = None;
            })
            .unwrap();
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                Some(&clients),
                t0 + 600_000.0,
                Some(&host),
                false,
            );
            let own = load_rules(&folder).dishes[DISH].ownership["102"].clone();
            assert_eq!(
                own.release_attempts, 0,
                "unreachable must not count as failed release"
            );
            println!("pass: unreachable-no-count");
        }
        "in-doubt-backoff-5m" => {
            // Item 6: while in_doubt and router is offline, recorder must NOT poll wifiGetConfig every 15s!
            update_rules(&folder, |f| {
                let d = f.dishes.entry(DISH.into()).or_default();
                d.router_id = Some(ROUTER.into());
                d.last_clients = clients.clone();
                let o = d.ownership.entry("102".into()).or_default();
                o.client_key = "102".into();
                o.client_id = Some(102);
                o.label = "Porch Lamp".into();
                o.in_doubt = true;
            })
            .unwrap();
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                Some(&clients),
                t0,
                Some(&host),
                false,
            );
            let own = load_rules(&folder).dishes[DISH].ownership["102"].clone();
            assert!(own.in_doubt);
            assert!(own.next_retry_ms.is_some());
            assert!(
                (own.next_retry_ms.unwrap() - (t0 + PAUSE_RETRY_MS)).abs() < 1.0,
                "must schedule 5m backoff"
            );
            // 15 seconds later, any_rule_due MUST be false!
            assert!(
                !any_rule_due(&folder, t0 + 15_000.0),
                "must NOT poll wifiGetConfig every 15s while in_doubt"
            );
            println!("pass: in-doubt-backoff-5m");
        }
        "crash-recovery" => {
            update_rules(&folder, |f| {
                let d = f.dishes.entry(DISH.into()).or_default();
                d.router_id = Some(ROUTER.into());
                d.last_clients = clients.clone();
                let o = d.ownership.entry("102".into()).or_default();
                o.client_key = "102".into();
                o.client_id = Some(102);
                o.label = "Porch Lamp".into();
                o.mac_address = Some("aa:bb:cc:00:01:02".into());
                o.in_doubt = true;
                o.rule_keys = vec!["device:102".into()];
            })
            .unwrap();
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                Some(&clients),
                t0,
                Some(&host),
                false,
            );
            let own = load_rules(&folder).dishes[DISH].ownership["102"].clone();
            assert!(!own.in_doubt);
            assert!(!own.rule_paused);
            println!("pass: crash-recovery");
        }
        "starlink-app-pause-unpause" => {
            // Item 4: blocked in Starlink app -> sets by_hand; when unblocked -> clears by_hand + sets overridden!
            upsert_device_rule(
                &folder,
                DISH,
                Some(ROUTER),
                "102",
                Some(102),
                "Porch Lamp",
                Some("aa:bb:cc:00:01:02"),
                0.0,
                true,
                MeterCycle::Daily,
                None,
                Some(always_block_schedule()),
                true,
                0.0,
                0.0,
                t0,
            )
            .unwrap();
            let mut blocked_clients = clients.clone();
            blocked_clients[1]["blocked"] = json!(true);
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                Some(&blocked_clients),
                t0,
                Some(&host),
                false,
            );
            assert!(load_rules(&folder).dishes[DISH].ownership["102"].by_hand);

            // User unpauses in Starlink app -> client read shows blocked: false.
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                Some(&clients),
                t0 + 300_000.0,
                Some(&host),
                false,
            );
            let dish = load_rules(&folder).dishes[DISH].clone();
            assert!(
                !dish.ownership["102"].by_hand,
                "by_hand must clear once unblocked"
            );
            assert_eq!(
                dish.pauses.get("102").and_then(|p| p.overridden),
                Some(true),
                "must not re-pause until next period"
            );
            println!("pass: starlink-app-pause-unpause");
        }
        "keep-paused-handover" => {
            // Item 7: "Keep paused and delete" hands device over as by_hand so recorder never releases it!
            upsert_device_rule(
                &folder,
                DISH,
                Some(ROUTER),
                "102",
                Some(102),
                "Porch Lamp",
                Some("aa:bb:cc:00:01:02"),
                0.0,
                true,
                MeterCycle::Daily,
                None,
                Some(always_block_schedule()),
                true,
                0.0,
                0.0,
                t0,
            )
            .unwrap();
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                Some(&clients),
                t0,
                Some(&host),
                false,
            );
            assert!(load_rules(&folder).dishes[DISH].ownership["102"].rule_paused);
            delete_rule(&folder, DISH, "device:102", true).unwrap();
            let own = load_rules(&folder).dishes[DISH].ownership["102"].clone();
            assert!(own.by_hand, "Keep paused must hand over as by_hand");
            assert!(!own.rule_paused);
            let mut blocked_clients = clients.clone();
            blocked_clients[1]["blocked"] = json!(true);
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                Some(&blocked_clients),
                t0 + 60_000.0,
                Some(&host),
                false,
            );
            assert!(load_rules(&folder).dishes[DISH].ownership["102"].by_hand);
            println!("pass: keep-paused-handover");
        }
        "overlap-and-hand-pause" => {
            upsert_device_rule(
                &folder,
                DISH,
                Some(ROUTER),
                "102",
                Some(102),
                "Porch Lamp",
                Some("aa:bb:cc:00:01:02"),
                0.0,
                true,
                MeterCycle::Daily,
                None,
                Some(always_block_schedule()),
                true,
                0.0,
                0.0,
                t0,
            )
            .unwrap();
            update_rules(&folder, |f| {
                let d = f.dishes.entry(DISH.into()).or_default();
                let g_rule = MeterRuleTerms {
                    client_key: "102".into(),
                    allocation_bytes: 0.0,
                    auto_pause: Some(true),
                    cycle: MeterCycle::Daily,
                    lifetime_rx: 0.0,
                    lifetime_tx: 0.0,
                    now_ms: t0,
                    group_id: Some("group-1".into()),
                    shared_allowance: None,
                    countdown_ms: None,
                    schedule: Some(always_block_schedule()),
                    charged_bytes: None,
                }
                .upsert(None);
                d.meta.insert(
                    g_rule.key(),
                    uplook_recorder::rules::RuleMeta {
                        label: "Porch Lamp".into(),
                        client_id: Some(102),
                        mac_address: Some("aa:bb:cc:00:01:02".into()),
                        enabled: true,
                    },
                );
                d.rules.push(g_rule);
            })
            .unwrap();
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                Some(&clients),
                t0,
                Some(&host),
                false,
            );
            let own = load_rules(&folder).dishes[DISH].ownership["102"].clone();
            assert!(own.rule_paused);
            assert_eq!(own.rule_keys.len(), 2);
            assert!(paused_by_rules(&folder, Some(DISH), Some("device:102")).is_empty());

            set_rule_enabled(&folder, DISH, "device:102", false).unwrap();
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                None,
                t0 + 60_000.0,
                Some(&host),
                false,
            );
            assert!(load_rules(&folder).dishes[DISH].ownership["102"].rule_paused);

            set_rule_enabled(&folder, DISH, "group-1:102", false).unwrap();
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                None,
                t0 + 120_000.0,
                Some(&host),
                false,
            );
            assert!(!load_rules(&folder).dishes[DISH].ownership["102"].rule_paused);

            note_manual_pause(
                &folder,
                DISH,
                "102",
                Some(102),
                "Porch Lamp",
                Some("aa:bb:cc:00:01:02"),
                true,
                t0 + 180_000.0,
            )
            .unwrap();
            assert!(paused_by_rules(&folder, None, None).is_empty());
            println!("pass: overlap-and-hand-pause");
        }
        "prefs-pick-before-update" => {
            // Item 2: pick saved ONLY in device-prefs.json (NOT in rules.json!) must still protect 102!
            let mut prefs = DevicePrefs::default();
            prefs.set_host(DISH, Some("102".into()));
            prefs.save(Some(&folder));
            upsert_device_rule(
                &folder,
                DISH,
                Some(ROUTER),
                "102",
                Some(102),
                "Porch Lamp",
                Some("aa:bb:cc:00:01:02"),
                0.0,
                true,
                MeterCycle::Daily,
                None,
                Some(always_block_schedule()),
                true,
                0.0,
                0.0,
                t0,
            )
            .unwrap();
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                Some(&clients),
                t0,
                None,
                false,
            );
            let own = load_rules(&folder).dishes[DISH].ownership["102"].clone();
            assert!(
                !own.rule_paused,
                "pick from device-prefs.json must protect 102"
            );
            println!("pass: prefs-pick-before-update");
        }
        "host-picked-disconnected" => {
            let empty_host = HostNetworkIdentity::default();
            assert!(
                check_host_for_pause(&clients, &clients[1], "102", None, None, &[], &empty_host)
                    .is_err()
            );
            assert!(
                check_host_for_pause(
                    &clients,
                    &clients[1],
                    "102",
                    None,
                    Some("mac:de:ad:be:ef:00:01"),
                    &[],
                    &empty_host,
                )
                .is_ok()
            );
            assert!(
                check_host_for_pause(
                    &clients,
                    &clients[1],
                    "102",
                    None,
                    Some("102"),
                    &[],
                    &empty_host,
                )
                .is_err()
            );
            assert!(
                check_host_for_pause(
                    &clients,
                    &clients[0],
                    "101",
                    None,
                    Some("mac:de:ad:be:ef:00:01"),
                    &[],
                    &host,
                )
                .is_err()
            );
            println!("pass: host-picked-disconnected");
        }
        "countdown-sleep-offline" => {
            upsert_device_rule(
                &folder,
                DISH,
                Some(ROUTER),
                "102",
                Some(102),
                "Porch Lamp",
                Some("aa:bb:cc:00:01:02"),
                0.0,
                true,
                MeterCycle::Daily,
                Some(3_600_000.0),
                None,
                true,
                0.0,
                0.0,
                t0,
            )
            .unwrap();
            update_rules(&folder, |f| {
                f.dishes.get_mut(DISH).unwrap().last_clients = clients.clone();
            })
            .unwrap();
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                None,
                t0 + 61.0 * 60_000.0,
                Some(&host),
                true,
            );
            assert!(load_rules(&folder).dishes[DISH].ownership["102"].rule_paused);

            upsert_device_rule(
                &folder,
                DISH,
                Some(ROUTER),
                "999",
                Some(999),
                "Away Tablet",
                Some("aa:bb:cc:00:09:99"),
                0.0,
                true,
                MeterCycle::Daily,
                None,
                Some(always_block_schedule()),
                true,
                0.0,
                0.0,
                t0,
            )
            .unwrap();
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                None,
                t0 + 62.0 * 60_000.0,
                Some(&host),
                false,
            );
            assert!(load_rules(&folder).dishes[DISH].ownership["999"].waiting_reconnect);
            println!("pass: countdown-sleep-offline");
        }
        "batch-release-failure" => {
            update_rules(&folder, |f| {
                let d = f.dishes.entry(DISH.into()).or_default();
                d.router_id = Some(ROUTER.into());
                d.last_clients = clients.clone();
                let o = d.ownership.entry("102".into()).or_default();
                o.client_key = "102".into();
                o.client_id = Some(102);
                o.label = "Porch Lamp".into();
                o.rule_paused = true;
            })
            .unwrap();
            let paused = paused_by_rules(&folder, None, None);
            assert_eq!(paused.len(), 1);
            let res = release_devices_now(&mut account, &folder, &paused);
            assert_eq!(res.still_paused.len(), 1);
            assert_eq!(res.still_paused[0].0, "Porch Lamp");
            println!("pass: batch-release-failure");
        }
        "group-controls-and-offline-edit" => {
            // Create a group with 102 (online) and 103 (offline later).
            let gid = upsert_group_rule(
                &folder,
                DISH,
                Some(ROUTER),
                None,
                "Kids devices",
                vec!["102".into(), "103".into()],
                &[
                    (
                        "102".into(),
                        Some(102),
                        "Porch Lamp".into(),
                        Some("AA:BB:CC:00:00:02".into()),
                    ),
                    (
                        "103".into(),
                        Some(103),
                        "Kids Tablet".into(),
                        Some("AA:BB:CC:00:00:03".into()),
                    ),
                ],
                10e9,
                true,
                MeterCycle::Daily,
                GroupAllowance::Pooled,
                Some(2.0 * 3_600_000.0),
                None,
                &clients,
                t0,
            )
            .unwrap();
            // Turn off whole group -> both member rules disabled.
            set_group_enabled(&folder, DISH, &gid, false).unwrap();
            let d = load_rules(&folder).dishes[DISH].clone();
            assert!(!d.meta[&format!("{gid}:102")].enabled);
            assert!(!d.meta[&format!("{gid}:103")].enabled);

            // Edit group while 103 is offline -> enabled stays false, 103 keeps label/id/mac.
            upsert_group_rule(
                &folder,
                DISH,
                Some(ROUTER),
                Some(&gid),
                "Kids devices",
                vec!["102".into(), "103".into()],
                &[
                    (
                        "102".into(),
                        Some(102),
                        "Porch Lamp".into(),
                        Some("AA:BB:CC:00:00:02".into()),
                    ),
                    (
                        "103".into(),
                        Some(103),
                        "Kids Tablet".into(),
                        Some("AA:BB:CC:00:00:03".into()),
                    ),
                ],
                15e9,
                true,
                MeterCycle::Daily,
                GroupAllowance::Pooled,
                Some(2.0 * 3_600_000.0),
                None,
                &clients,
                t0 + 1000.0,
            )
            .unwrap();
            let d = load_rules(&folder).dishes[DISH].clone();
            assert!(!d.meta[&format!("{gid}:103")].enabled);
            assert_eq!(d.meta[&format!("{gid}:103")].label, "Kids Tablet");
            assert_eq!(d.meta[&format!("{gid}:103")].client_id, Some(103));
            assert_eq!(
                d.meta[&format!("{gid}:103")].mac_address.as_deref(),
                Some("AA:BB:CC:00:00:03")
            );

            // Turn group back on and restart countdown for whole group.
            set_group_enabled(&folder, DISH, &gid, true).unwrap();
            restart_group(&folder, DISH, &gid, t0 + 3_600_000.0).unwrap();
            let d = load_rules(&folder).dishes[DISH].clone();
            assert!(d.meta[&format!("{gid}:102")].enabled);
            assert!(d.meta[&format!("{gid}:103")].enabled);
            for r in d
                .rules
                .iter()
                .filter(|r| r.group_id.as_deref() == Some(&gid))
            {
                assert_eq!(r.countdown_started_ms(), t0 + 3_600_000.0);
            }

            // Removing 103 cleans up its stale meta entry.
            upsert_group_rule(
                &folder,
                DISH,
                Some(ROUTER),
                Some(&gid),
                "Kids devices",
                vec!["102".into()],
                &[(
                    "102".into(),
                    Some(102),
                    "Porch Lamp".into(),
                    Some("AA:BB:CC:00:00:02".into()),
                )],
                15e9,
                true,
                MeterCycle::Daily,
                GroupAllowance::Pooled,
                Some(2.0 * 3_600_000.0),
                None,
                &clients,
                t0 + 4_000_000.0,
            )
            .unwrap();
            let d = load_rules(&folder).dishes[DISH].clone();
            assert!(!d.meta.contains_key(&format!("{gid}:103")));
            println!("pass: group-controls-and-offline-edit");
        }
        "wording-checks" => {
            assert_eq!(
                PAUSE_STOPPED_MESSAGE,
                "Stopped trying to pause after 3 attempts"
            );
            assert_eq!(
                countdown_explanation(2.0 * 3_600_000.0),
                "Pauses after 2h, until you restart it"
            );
            assert!(would_pause_immediately(
                true,
                Some(&always_block_schedule()),
                None,
                t0
            ));
            assert!(!would_pause_immediately(
                false,
                Some(&always_block_schedule()),
                None,
                t0
            ));
            // Item 6: all-day every-day pause must say "No change scheduled".
            let always_summary = format_schedule_summary(&always_block_schedule(), t0);
            assert!(
                always_summary.contains("No change scheduled"),
                "expected 'No change scheduled', got {always_summary}"
            );
            // Item 7: Allow-only schedule must say "Next: allowed again" or "Next: pauses".
            let allow_sched = Schedule {
                mode: ScheduleMode::Allow,
                windows: vec![ScheduleWindow {
                    weekdays: vec![0, 1, 2, 3, 4, 5, 6],
                    start_minute: 8 * 60,
                    end_minute: 20 * 60,
                    from_date: None,
                    to_date: None,
                }],
            };
            let allow_summary = format_schedule_summary(&allow_sched, t0);
            assert!(
                allow_summary.contains("Next: allowed again ")
                    || allow_summary.contains("Next: pauses "),
                "unexpected allow summary: {allow_summary}"
            );
            assert!(
                !allow_summary.contains("resumes"),
                "must not say resumes: {allow_summary}"
            );
            // Verify both states explicitly by picking timestamps inside and outside 08:00-20:00.
            let s1 = format_schedule_summary(&allow_sched, t0);
            let s2 = format_schedule_summary(&allow_sched, t0 + 12.0 * 3_600_000.0);
            assert!(
                (s1.contains("Next: allowed again ") && s2.contains("Next: pauses "))
                    || (s2.contains("Next: allowed again ") && s1.contains("Next: pauses ")),
                "expected both transitions across 12h: s1={s1}, s2={s2}"
            );
            println!("pass: wording-checks");
        }
        other => {
            eprintln!("unknown case: {other}");
            std::process::exit(2);
        }
    }
}
