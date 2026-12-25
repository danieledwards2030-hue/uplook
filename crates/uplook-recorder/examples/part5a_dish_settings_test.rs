//! Integration harness for Part 5A dish settings against `tools/fake-starlink.py`.
//! Invoked by `tools/test-part5a-dish-settings.py`. No unit-test suite.

use std::env;
use uplook_cloud::{Account, CloudError, Session, SnowMeltMode};
use uplook_recorder::dish_settings::{
    SleepStatus, format_minutes_12h, format_minutes_24h, local_to_utc_minutes, parse_dish_config,
    sleep_status_with_offset, sleep_wake_overdue, utc_to_local_minutes,
};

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
            account.set_update_deferral(DISH, true).unwrap();
            let cfg = parse_dish_config(&account.dish_config(DISH).unwrap()).unwrap();
            assert!(cfg.swupdate_three_day_deferral_enabled);
            account.set_update_deferral(DISH, false).unwrap();
            let cfg2 = parse_dish_config(&account.dish_config(DISH).unwrap()).unwrap();
            assert!(!cfg2.swupdate_three_day_deferral_enabled);
            println!("pass: update-window-and-deferral");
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
