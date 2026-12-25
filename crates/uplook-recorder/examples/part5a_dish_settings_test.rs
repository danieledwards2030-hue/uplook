//! Integration harness for Part 5A dish settings against `tools/fake-starlink.py`.
//! Invoked by `tools/test-part5a-dish-settings.py`. No unit-test suite.

use std::env;
use uplook_cloud::{Account, CloudError, Session, SnowMeltMode};
use uplook_core::telemetry::{OutageEvent, Severity};
use uplook_recorder::dish_settings::{
    SleepStatus, format_minutes_12h, format_minutes_24h, format_sleep_length, format_update_window,
    local_to_utc_minutes, overdue_wake_ms, parse_dish_config, sleep_status_with_offset,
    sleep_wake_overdue, utc_to_local_minutes,
};
use uplook_recorder::notify::{describe_outage, format_readable_seconds, outage_is_news};

const DISH: &str = "ut-fake-001";

fn fake_account(port: u16) -> Account {
    let session = Session::new(vec![("Starlink.Com.Sso".into(), "fake-local".into())]);
    Account::against_local(session, port)
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let port: u16 = args[1].parse().expect("port");
    let case = args[2].as_str();
    let mut account = fake_account(port);

    match case {
        "snow-melt-writes" => {
            let raw = account.dish_config(DISH).unwrap();
            let cfg = parse_dish_config(&raw).expect("valid config object");
            assert_eq!(cfg.snow_melt(), SnowMeltMode::Auto);
            account
                .set_snow_melt_mode(DISH, SnowMeltMode::AlwaysOn)
                .unwrap();
            let after = parse_dish_config(&account.dish_config(DISH).unwrap()).unwrap();
            assert_eq!(after.snow_melt(), SnowMeltMode::AlwaysOn);
            account
                .set_snow_melt_mode(DISH, SnowMeltMode::AlwaysOff)
                .unwrap();
            let after2 = parse_dish_config(&account.dish_config(DISH).unwrap()).unwrap();
            assert_eq!(after2.snow_melt(), SnowMeltMode::AlwaysOff);
            account
                .set_snow_melt_mode(DISH, SnowMeltMode::Auto)
                .unwrap();
            let after3 = parse_dish_config(&account.dish_config(DISH).unwrap()).unwrap();
            assert_eq!(after3.snow_melt(), SnowMeltMode::Auto);
            println!("pass: snow-melt-writes");
        }
        "sleep-validation-and-midnight-utc" => {
            // Invalid values rejected BEFORE sending anything.
            assert!(
                account
                    .set_sleep_schedule_changes(DISH, Some(true), Some(1440), Some(60))
                    .is_err()
            );
            assert!(
                account
                    .set_sleep_schedule_changes(DISH, Some(true), Some(0), Some(0))
                    .is_err()
            );
            assert!(
                account
                    .set_sleep_schedule_changes(DISH, Some(true), Some(0), Some(1441))
                    .is_err()
            );
            assert!(
                account
                    .set_sleep_schedule_changes(DISH, None, None, None)
                    .is_err()
            );
            // Omitted start_minutes means 0 (midnight UTC), NOT unset!
            let raw = account.dish_config(DISH).unwrap();
            assert!(
                raw.get("powerSaveStartMinutes").is_none(),
                "wire reply must omit 0"
            );
            let cfg = parse_dish_config(&raw).expect("valid config");
            assert_eq!(cfg.power_save_start_minutes, 0);
            assert!(!cfg.power_save_mode);
            // Turn on sleep schedule with start=0 (midnight UTC) and duration=360 (6h).
            account
                .set_sleep_schedule_changes(DISH, Some(true), Some(0), Some(360))
                .unwrap();
            let after = parse_dish_config(&account.dish_config(DISH).unwrap()).unwrap();
            assert!(after.power_save_mode);
            assert_eq!(after.power_save_start_minutes, 0);
            assert_eq!(after.power_save_duration_minutes, 360);
            println!("pass: sleep-validation-and-midnight-utc");
        }
        "sleep-crossing-midnight-and-dst" => {
            // Window crossing midnight in PST (UTC-8 = -480): 23:00 local -> 06:00 local (420 min).
            let pst_offset = -480;
            let pdt_offset = -420;
            let start_utc = local_to_utc_minutes(23 * 60, pst_offset);
            assert_eq!(start_utc, 7 * 60); // 07:00 UTC
            let cfg = uplook_recorder::dish_settings::DishConfigState {
                snow_melt_mode: "AUTO".into(),
                power_save_mode: true,
                power_save_start_minutes: start_utc,
                power_save_duration_minutes: 420,
                swupdate_reboot_hour: 3,
                swupdate_three_day_deferral_enabled: false,
            };
            // Base day: 2026-01-10 00:00:00 UTC
            let day_utc_ms = 1_768_003_200_000.0;
            // 07:30 UTC = 23:30 PST (asleep until 6:00 AM)
            match sleep_status_with_offset(&cfg, day_utc_ms + 450.0 * 60_000.0, pst_offset) {
                SleepStatus::Asleep {
                    wake_local_label, ..
                } => assert_eq!(wake_local_label, "6:00 AM"),
                other => panic!("expected Asleep at 23:30 PST, got {other:?}"),
            }
            // 13:59 UTC = 05:59 PST (still asleep)
            assert!(matches!(
                sleep_status_with_offset(&cfg, day_utc_ms + 839.0 * 60_000.0, pst_offset),
                SleepStatus::Asleep { .. }
            ));
            // 14:05 UTC = 06:05 PST (5 min after wake -> WakeGrace, suppress offline alert!)
            assert!(matches!(
                sleep_status_with_offset(&cfg, day_utc_ms + 845.0 * 60_000.0, pst_offset),
                SleepStatus::WakeGrace {
                    since_wake_min: 5,
                    ..
                }
            ));
            assert!(!sleep_wake_overdue(
                &cfg,
                day_utc_ms + 400.0 * 60_000.0,
                day_utc_ms + 845.0 * 60_000.0
            ));
            // 14:16 UTC = 06:16 PST (16 min after wake -> Awake, overdue alert fires!)
            let at_overdue = day_utc_ms + 856.0 * 60_000.0;
            assert!(matches!(
                sleep_status_with_offset(&cfg, at_overdue, pst_offset),
                SleepStatus::Awake { .. }
            ));
            assert!(sleep_wake_overdue(
                &cfg,
                day_utc_ms + 400.0 * 60_000.0,
                at_overdue
            ));
            // Reported after wake -> NOT overdue!
            assert!(!sleep_wake_overdue(
                &cfg,
                day_utc_ms + 842.0 * 60_000.0,
                at_overdue
            ));
            // Clock change: in PDT (-420), same UTC start (07:00 UTC) shifts 1h later to 00:00–07:00!
            let shifted_start = utc_to_local_minutes(start_utc, pdt_offset);
            assert_eq!(format_minutes_24h(shifted_start), "00:00");
            match sleep_status_with_offset(&cfg, day_utc_ms + 450.0 * 60_000.0, pdt_offset) {
                SleepStatus::Asleep {
                    wake_local_label, ..
                } => assert_eq!(wake_local_label, "7:00 AM"),
                other => panic!("expected Asleep until 7:00 AM after DST shift, got {other:?}"),
            }
            assert_eq!(format_minutes_12h(0), "12:00 AM");
            assert_eq!(format_sleep_length(360), "6 h");
            assert_eq!(format_sleep_length(390), "6 h 30 min");
            assert_eq!(format_sleep_length(45), "45 min");
            // overdue_wake_ms keys to the exact wake time, NOT UTC day — identical past midnight UTC.
            let wake_at_14 = overdue_wake_ms(&cfg, day_utc_ms + 400.0 * 60_000.0, at_overdue)
                .expect("should be overdue at 14:16 UTC");
            let wake_past_midnight = overdue_wake_ms(
                &cfg,
                day_utc_ms + 400.0 * 60_000.0,
                day_utc_ms + 24.0 * 3_600_000.0 + 5.0 * 60_000.0,
            )
            .expect("should still be overdue past midnight UTC");
            assert_eq!(wake_at_14, wake_past_midnight);
            println!("pass: sleep-crossing-midnight-and-dst");
        }
        "update-window-and-deferral" => {
            assert!(account.set_update_window(DISH, 4).is_err());
            assert!(account.set_update_window(DISH, 0).is_err());
            for h in [3, 9, 15, 21] {
                account.set_update_window(DISH, h).unwrap();
                let cfg = parse_dish_config(&account.dish_config(DISH).unwrap()).unwrap();
                assert_eq!(cfg.swupdate_reboot_hour, h);
            }
            // Midpoint window labels (hour 0 is Overnight, no raw values shown).
            assert_eq!(
                format_update_window(0),
                "Overnight, around 3 AM (12 AM to 6 AM)"
            );
            assert_eq!(
                format_update_window(3),
                "Overnight, around 3 AM (12 AM to 6 AM)"
            );
            assert_eq!(
                format_update_window(6),
                "Morning, around 9 AM (6 AM to 12 PM)"
            );
            assert_eq!(
                format_update_window(9),
                "Morning, around 9 AM (6 AM to 12 PM)"
            );
            assert_eq!(
                format_update_window(12),
                "Afternoon, around 3 PM (12 PM to 6 PM)"
            );
            assert_eq!(
                format_update_window(15),
                "Afternoon, around 3 PM (12 PM to 6 PM)"
            );
            assert_eq!(
                format_update_window(18),
                "Evening, around 9 PM (6 PM to 12 AM)"
            );
            assert_eq!(
                format_update_window(21),
                "Evening, around 9 PM (6 PM to 12 AM)"
            );
            for h in [0, 3, 6, 9, 12, 15, 18, 21] {
                assert!(!format_update_window(h).to_lowercase().contains("value"));
                assert!(!format_update_window(h).to_lowercase().contains("default"));
            }
            account.set_update_deferral(DISH, true).unwrap();
            let cfg = parse_dish_config(&account.dish_config(DISH).unwrap()).unwrap();
            assert!(cfg.swupdate_three_day_deferral_enabled);
            account.set_update_deferral(DISH, false).unwrap();
            let cfg2 = parse_dish_config(&account.dish_config(DISH).unwrap()).unwrap();
            assert!(!cfg2.swupdate_three_day_deferral_enabled);
            println!("pass: update-window-and-deferral");
        }
        "sleeping-outage-format" => {
            let sleep_ev = OutageEvent {
                start_ms: 1_768_003_200_000.0,
                duration_ms: 21_600_000.0,
                cause: "SLEEPING".into(),
                severity: Severity::Advisory,
                band_switch: None,
            };
            assert!(!outage_is_news(&sleep_ev, 1_768_024_800_000.0));
            assert_eq!(describe_outage(&sleep_ev), "Scheduled sleep (6 h)");
            assert_eq!(format_readable_seconds(21_600.0), "6 h");
            assert_eq!(format_readable_seconds(3_900.0), "1 h 5 min");
            assert_eq!(format_readable_seconds(120.0), "2 min");
            assert_eq!(format_readable_seconds(12.0), "12 s");
            println!("pass: sleeping-outage-format");
        }
        "omitted-defaults" => {
            let raw = account.dish_config(DISH).unwrap();
            let cfg = parse_dish_config(&raw).unwrap();
            assert_eq!(cfg.snow_melt(), SnowMeltMode::Auto);
            assert!(!cfg.power_save_mode);
            assert_eq!(cfg.power_save_start_minutes, 0);
            assert_eq!(cfg.power_save_duration_minutes, 0);
            assert_eq!(cfg.swupdate_reboot_hour, 0);
            assert!(!cfg.swupdate_three_day_deferral_enabled);
            println!("pass: omitted-defaults");
        }
        "refused" => {
            let err = account
                .set_snow_melt_mode(DISH, SnowMeltMode::AlwaysOn)
                .unwrap_err();
            assert!(matches!(err, CloudError::Device(_)), "got {err:?}");
            println!("pass: refused");
        }
        "no-effect" => {
            account
                .set_snow_melt_mode(DISH, SnowMeltMode::AlwaysOn)
                .unwrap();
            let after = parse_dish_config(&account.dish_config(DISH).unwrap()).unwrap();
            assert_eq!(after.snow_melt(), SnowMeltMode::Auto);
            println!("pass: no-effect");
        }
        "lost-applied" => {
            let err = account
                .set_snow_melt_mode(DISH, SnowMeltMode::AlwaysOn)
                .unwrap_err();
            assert!(matches!(err, CloudError::Unreachable(_)), "got {err:?}");
            let after = parse_dish_config(&account.dish_config(DISH).unwrap()).unwrap();
            assert_eq!(after.snow_melt(), SnowMeltMode::AlwaysOn);
            println!("pass: lost-applied");
        }
        "lost-not-applied" => {
            let err = account
                .set_snow_melt_mode(DISH, SnowMeltMode::AlwaysOn)
                .unwrap_err();
            assert!(matches!(err, CloudError::Unreachable(_)), "got {err:?}");
            let after = parse_dish_config(&account.dish_config(DISH).unwrap()).unwrap();
            assert_eq!(after.snow_melt(), SnowMeltMode::Auto);
            println!("pass: lost-not-applied");
        }
        "http-504-applied" => {
            let err = account
                .set_snow_melt_mode(DISH, SnowMeltMode::AlwaysOn)
                .unwrap_err();
            assert!(
                matches!(err, CloudError::Device(ref e) if e.http_status == Some(504)),
                "got {err:?}"
            );
            let after = parse_dish_config(&account.dish_config(DISH).unwrap()).unwrap();
            assert_eq!(after.snow_melt(), SnowMeltMode::AlwaysOn);
            println!("pass: http-504-applied");
        }
        "status4-applied" => {
            let err = account
                .set_snow_melt_mode(DISH, SnowMeltMode::AlwaysOn)
                .unwrap_err();
            assert!(
                matches!(err, CloudError::Device(ref e) if e.grpc_status == 4.0),
                "got {err:?}"
            );
            let after = parse_dish_config(&account.dish_config(DISH).unwrap()).unwrap();
            assert_eq!(after.snow_melt(), SnowMeltMode::AlwaysOn);
            println!("pass: status4-applied");
        }
        "status14-not-applied" => {
            let err = account
                .set_snow_melt_mode(DISH, SnowMeltMode::AlwaysOn)
                .unwrap_err();
            assert!(
                matches!(err, CloudError::Device(ref e) if e.grpc_status == 14.0),
                "got {err:?}"
            );
            let after = parse_dish_config(&account.dish_config(DISH).unwrap()).unwrap();
            assert_eq!(after.snow_melt(), SnowMeltMode::Auto);
            println!("pass: status14-not-applied");
        }
        "unreadable-applied" => {
            let err = account
                .set_snow_melt_mode(DISH, SnowMeltMode::AlwaysOn)
                .unwrap_err();
            assert!(
                matches!(err, CloudError::Unreadable(_) | CloudError::Device(_)),
                "got {err:?}"
            );
            let after = parse_dish_config(&account.dish_config(DISH).unwrap()).unwrap();
            assert_eq!(after.snow_melt(), SnowMeltMode::AlwaysOn);
            println!("pass: unreadable-applied");
        }
        "offline" => {
            let r_err = account.dish_config(DISH).unwrap_err();
            assert!(matches!(r_err, CloudError::Device(_)), "got {r_err:?}");
            let w_err = account
                .set_snow_melt_mode(DISH, SnowMeltMode::AlwaysOn)
                .unwrap_err();
            assert!(matches!(w_err, CloudError::Device(_)), "got {w_err:?}");
            println!("pass: offline");
        }
        other => panic!("unknown case: {other}"),
    }
}
