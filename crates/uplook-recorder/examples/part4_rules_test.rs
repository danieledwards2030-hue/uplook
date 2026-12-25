//! Integration harness that exercises Part 4 rules against a live `tools/fake-starlink.py`
//! server (no unit-test suite). Invoked by `tools/test-part4-rules.py`.

use serde_json::{Value, json};
use std::path::PathBuf;
use uplook_cloud::{Account, Session};
use uplook_core::data_meter::{MeterCycle, MeterRuleTerms};
use uplook_core::host_identity::HostNetworkIdentity;
use uplook_core::schedule::{Schedule, ScheduleMode, ScheduleWindow};
use uplook_recorder::rules::{
    MAX_PAUSE_ATTEMPTS, PAUSE_STOPPED_MESSAGE, RELEASE_FAST_RETRY_MS, RELEASE_SLOW_RETRY_MS,
    check_host_for_pause, countdown_explanation, evaluate_and_apply_dish, load_rules,
    note_manual_pause, paused_by_rules, release_devices_now, set_rule_enabled, update_rules,
    upsert_device_rule, would_pause_immediately,
};

const DISH: &str = "ut00000000-00000000-00000000";
const ROUTER: &str = "Router-010000000000000000000001";

fn fake_account(port: u16) -> Account {
    let session = Session::new(vec![("Starlink.Com.Sso".into(), "fake-local".into())]);
    Account::against_local(session, port)
}

fn live_clients() -> Vec<Value> {
    vec![
        json!({
            "clientId": 101,
            "macAddress": "aa:bb:cc:00:01:01",
            "ipAddress": "192.168.1.10",
            "givenName": "Desk Laptop",
            "role": "CLIENT",
            "blocked": false,
            "rxStats": { "bytes": 1_000_000 },
            "txStats": { "bytes": 200_000 },
        }),
        json!({
            "clientId": 102,
            "macAddress": "aa:bb:cc:00:01:02",
            "ipAddress": "192.168.1.11",
            "givenName": "Porch Lamp",
            "role": "CLIENT",
            "blocked": false,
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
                    &host,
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
            // First 3 attempts must schedule 5m retry; 4th must schedule 60m retry.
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
                    &host,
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
                &host,
                false,
            );
            let own = load_rules(&folder).dishes[DISH].ownership["102"].clone();
            assert!(!own.rule_paused && !own.still_paused);
            assert_eq!(own.release_attempts, 0);
            println!("pass: release-reads-real-state-first");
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
                &host,
                false,
            );
            let own = load_rules(&folder).dishes[DISH].ownership["102"].clone();
            assert_eq!(
                own.pause_attempts, 0,
                "unreachable must not count as failed pause"
            );
            // Also verify unreachable does not count as failed release.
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
                &host,
                false,
            );
            let own = load_rules(&folder).dishes[DISH].ownership["102"].clone();
            assert_eq!(
                own.release_attempts, 0,
                "unreachable must not count as failed release"
            );
            println!("pass: unreachable-no-count");
        }
        "crash-recovery" => {
            // Simulate crash right after saving in_doubt=true before send.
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
            // Router currently has 102 unblocked, so reconcile clears in_doubt & rule_paused.
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                Some(&clients),
                t0,
                &host,
                false,
            );
            let own = load_rules(&folder).dishes[DISH].ownership["102"].clone();
            assert!(!own.in_doubt);
            assert!(!own.rule_paused);
            println!("pass: crash-recovery");
        }
        "overlap-and-hand-pause" => {
            // Add two overlapping rules covering 102 (one device rule + one group rule).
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
            // First eval pauses 102 under BOTH rules.
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                Some(&clients),
                t0,
                &host,
                false,
            );
            let own = load_rules(&folder).dishes[DISH].ownership["102"].clone();
            assert!(own.rule_paused);
            assert_eq!(own.rule_keys.len(), 2);

            // Deleting device rule while group rule still holds it must NOT offer to release 102.
            let only_this = paused_by_rules(&folder, Some(DISH), Some("device:102"));
            assert!(
                only_this.is_empty(),
                "must not release while group rule still holds it"
            );

            // Disable device rule -> 102 must STAY paused because group-1 still holds it!
            set_rule_enabled(&folder, DISH, "device:102", false).unwrap();
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                None,
                t0 + 60_000.0,
                &host,
                false,
            );
            assert!(load_rules(&folder).dishes[DISH].ownership["102"].rule_paused);

            // Disable second rule -> NOW 102 is released!
            set_rule_enabled(&folder, DISH, "group-1:102", false).unwrap();
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                None,
                t0 + 120_000.0,
                &host,
                false,
            );
            assert!(!load_rules(&folder).dishes[DISH].ownership["102"].rule_paused);

            // Manual pause in Uplook must never be auto-released.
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
        "host-picked-disconnected" => {
            let empty_host = HostNetworkIdentity::default();
            // No pick, none detected -> MUST refuse.
            assert!(
                check_host_for_pause(&clients, &clients[1], "102", None, None, &[], &empty_host)
                    .is_err()
            );
            // Picked host NOT connected to dish -> MUST allow pausing 102.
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
            // Target matches pick -> MUST refuse.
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
            // Target matches auto-detected even when pick is something else -> MUST refuse.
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
            // Countdown of 60m on 102.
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
            // Seed last_clients so local tick works with NO fresh RouterClients poll.
            update_rules(&folder, |f| {
                f.dishes.get_mut(DISH).unwrap().last_clients = clients.clone();
            })
            .unwrap();
            // Simulate waking from sleep 61m later -> immediately pauses 102!
            evaluate_and_apply_dish(
                &mut account,
                None,
                &folder,
                DISH,
                ROUTER,
                None,
                t0 + 61.0 * 60_000.0,
                &host,
                true,
            );
            assert!(load_rules(&folder).dishes[DISH].ownership["102"].rule_paused);

            // Offline device 999 sets waiting_reconnect = true.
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
                &host,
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
            println!("pass: wording-checks");
        }
        other => {
            eprintln!("unknown case: {other}");
            std::process::exit(2);
        }
    }
}
