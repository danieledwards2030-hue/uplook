//! What each tool does. Nothing returned names the account, the devices or the place.

use crate::store::{Lock, Store};
use dishy_cloud::{Account, CloudError, Device, DeviceKind, Read, main_router, number};
use dishy_core::{alignment, obstruction, telemetry};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};

type Answer = Result<Value, String>;

const MINUTE_MS: i64 = 60_000;
const TEST_GAP_MS: i64 = 30 * MINUTE_MS;
const TESTS_A_DAY: usize = 4;
const DAY_MS: i64 = 24 * 60 * MINUTE_MS;
/// The router is a small box that has rebooted under load. Ask it no more often.
const ASK_ROUTER_EVERY_MS: i64 = 5_000;
/// Below the minute at which many MCP clients give up on a call.
const WAIT_FOR_RESULT: Duration = Duration::from_secs(45);
const GIVE_UP_ON_TEST_MS: i64 = 10 * MINUTE_MS;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kept {
    Devices,
    Status,
    History,
    Map,
    Usage,
}

impl Kept {
    /// How long an answer is reused, so that a busy agent adds no load.
    fn good_for(self) -> Duration {
        Duration::from_secs(match self {
            Self::Status => 10,
            Self::History => 30,
            Self::Devices => 60,
            Self::Map => 300,
            Self::Usage => 900,
        })
    }
}

pub struct Starlink {
    store: Store,
    account: Option<Account>,
    /// The login file as last read or written, to notice a new one.
    sealed: Vec<u8>,
    kept: HashMap<Kept, (Instant, Value)>,
    devices: Vec<Device>,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn iso(ms: f64) -> Value {
    chrono::DateTime::from_timestamp_millis(ms as i64).map_or(Value::Null, |at| {
        at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true).into()
    })
}

fn round(value: f64, places: i32) -> f64 {
    let scale = 10_f64.powi(places);
    (value * scale).round() / scale
}

fn mbps(bps: f64) -> f64 {
    round(bps / 1e6, 2)
}

impl Starlink {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            account: None,
            sealed: Vec::new(),
            kept: HashMap::new(),
            devices: Vec::new(),
        }
    }

    /// Run something against the account, then keep whatever new tokens it was given.
    fn ask<T>(
        &mut self,
        _held: &Lock,
        run: impl FnOnce(&mut Account) -> Result<T, CloudError>,
    ) -> Result<T, String> {
        let sealed = self.store.sealed_login().ok_or(
            "There is no Starlink login on this server yet. Its owner needs to run `starlink-login` \
             on their computer and `starlink-mcp add-login` here.",
        )?;
        if self.account.is_none() || sealed != self.sealed {
            let session = self.store.open_login(&sealed)?;
            self.account = Some(match std::env::var("STARLINK_MCP_STAND_IN_PORT") {
                Ok(port) => Account::against_local(session, port.parse().map_err(|_| "bad port")?),
                Err(_) => Account::new(session),
            });
            self.sealed = sealed;
            self.kept.clear();
        }
        let account = self.account.as_mut().ok_or("no account")?;
        let before = account.session().clone();
        let answer = run(account);
        if *account.session() != before {
            self.sealed = self.store.save_login(account.session())?;
        }
        answer.map_err(|error| match error {
            CloudError::SignedOut => {
                "Starlink has ended this login. Its owner needs to sign in again: run \
                `starlink-login` on their computer and `starlink-mcp add-login` here."
                    .into()
            }
            other => {
                // A refusal can quote the device's id back.
                let mut text = other.to_string();
                for device in &self.devices {
                    text = text.replace(&device.id, "<device>");
                }
                text
            }
        })
    }

    fn kept(&self, what: Kept) -> Option<Value> {
        let (at, value) = self.kept.get(&what)?;
        (at.elapsed() < what.good_for()).then(|| value.clone())
    }

    /// The dishes on the account, the one that reported last first.
    fn dishes(&mut self, held: &Lock) -> Result<Vec<Device>, String> {
        if self.kept(Kept::Devices).is_none() {
            self.devices = self.ask(held, Account::devices)?;
            self.kept
                .insert(Kept::Devices, (Instant::now(), Value::Null));
        }
        let mut dishes: Vec<_> = self
            .devices
            .iter()
            .filter(|d| d.kind == DeviceKind::Dish)
            .cloned()
            .collect();
        dishes.sort_by(|a, b| b.reported_ms.total_cmp(&a.reported_ms));
        if dishes.is_empty() {
            Err("This account lists no dish.".into())
        } else {
            Ok(dishes)
        }
    }

    fn dish(&mut self, held: &Lock, what: Read, keep: Kept) -> Answer {
        let id = self.dishes(held)?.remove(0).id;
        if let Some(value) = self.kept(keep) {
            return Ok(value);
        }
        let value = self.ask(held, |account| account.read(&id, what))?;
        if !value.is_object() {
            return Err("The dish sent an empty reply.".into());
        }
        self.kept.insert(keep, (Instant::now(), value.clone()));
        Ok(value)
    }

    fn dish_status(&mut self, held: &Lock) -> Answer {
        self.dish(held, Read::DishStatus, Kept::Status)
    }

    pub fn status(&mut self) -> Answer {
        let held = self.store.lock()?;
        let dishes = self.dishes(&held)?;
        let dish = &dishes[0];
        let of = |column: &str| dish.get(column).and_then(number);
        let others: Vec<_> = dishes[1..].iter().map(|d| iso(d.reported_ms)).collect();
        let last_report = json!({
            "at": iso(dish.reported_ms),
            "seconds_ago": ((now_ms() as f64 - dish.reported_ms) / 1000.0).round(),
            "signal_quality_0_to_1": of("SignalQuality"),
            "obstructed_percent_of_time": of("ObstructionPercentTime"),
        });
        let status = match self.dish_status(&held) {
            Ok(status) => status,
            // Out of reach is itself the answer: say when it was last heard from.
            Err(why) => {
                return Ok(json!({
                    "reachable_now": false, "why": why, "last_report": last_report,
                    "other_dishes_last_reported": others,
                }));
            }
        };
        let at = |path: &str| status.pointer(path).and_then(number);
        let alerts = status["alerts"].as_object().into_iter().flatten();
        let alerts: Vec<_> = alerts
            .filter(|(_, on)| **on == true)
            .map(|(name, _)| name)
            .collect();
        let outage = status["outage"]
            .is_object()
            .then(|| status["outage"]["cause"].clone());
        Ok(json!({
            "reachable_now": true,
            "current_outage": outage,
            "uptime_hours": at("/deviceState/uptimeS").map(|s| round(s / 3600.0, 1)),
            // proto3 leaves out a zero.
            "download_mbps_in_use": mbps(at("/downlinkThroughputBps").unwrap_or(0.0)),
            "upload_mbps_in_use": mbps(at("/uplinkThroughputBps").unwrap_or(0.0)),
            "latency_ms": at("/popPingLatencyMs").map(|ms| round(ms, 1)),
            "packet_loss_percent": round(at("/popPingDropRate").unwrap_or(0.0) * 100.0, 2),
            "sky_obstructed_percent":
                round(at("/obstructionStats/fractionObstructed").unwrap_or(0.0) * 100.0, 3),
            "currently_obstructed": status["obstructionStats"]["currentlyObstructed"] == true,
            "aligned": alignment::alignment(&status).is_aligned,
            "active_alerts": alerts,
            "service_state": status["disablementCode"],
            "software_update": status["softwareUpdateState"],
            "hardware": status["deviceInfo"]["hardwareVersion"],
            "software": status["deviceInfo"]["softwareVersion"],
            "last_report": last_report,
            "other_dishes_last_reported": others,
        }))
    }

    pub fn obstructions(&mut self) -> Answer {
        let held = self.store.lock()?;
        let status = self.dish_status(&held)?;
        let map = self.dish(&held, Read::ObstructionMap, Kept::Map)?;
        let facing = number(&status["boresightAzimuthDeg"]).unwrap_or(0.0);
        let survey = obstruction::survey(&map, facing, alignment::is_mini(&status))
            .ok_or("The dish sent no usable obstruction map.")?;
        let stats = &status["obstructionStats"];
        let sectors: Vec<_> = survey
            .sectors
            .iter()
            .map(|sector| {
                json!({
                    "direction": sector.direction,
                    "cells_seen": sector.cells_seen,
                    "cells_partly_blocked": sector.cells_partly_blocked,
                    "cells_blocked": sector.cells_blocked,
                    "blocked_up_to_elevation_deg":
                        sector.blocked_up_to_elevation_deg.map(|deg| round(deg, 0)),
                })
            })
            .collect();
        Ok(json!({
            "sky_obstructed_percent": round(number(&stats["fractionObstructed"]).unwrap_or(0.0) * 100.0, 3),
            "currently_obstructed": stats["currentlyObstructed"] == true,
            "hours_of_data": number(&stats["validS"]).map(|s| round(s / 3600.0, 1)),
            "percent_of_sky_mapped": round(survey.percent_of_sky_mapped, 1),
            "by_direction": sectors,
        }))
    }

    pub fn alignment(&mut self) -> Answer {
        let held = self.store.lock()?;
        let status = self.dish_status(&held)?;
        let a = alignment::alignment(&status);
        let elevation_ok = a.elevation_deg > a.lowest_good_elevation_deg
            && a.elevation_deg < a.highest_good_elevation_deg;
        let verdict = if !a.is_valid {
            "The dish has not worked out which way it faces yet."
        } else if a.is_aligned {
            "Aligned. Nothing to do, even if it is not exactly on target."
        } else if !elevation_ok {
            "Not aligned: the tilt is outside the good range."
        } else {
            "Not aligned: the direction is too far off."
        };
        Ok(json!({
            "verdict": verdict,
            "aligned": a.is_aligned,
            "direction_deg": round(a.azimuth_deg.rem_euclid(360.0), 1),
            "target_direction_deg": round(a.desired_azimuth_deg.rem_euclid(360.0), 1),
            "turn_clockwise_by_deg": round(-a.azimuth_error_deg, 1),
            "elevation_deg": round(a.elevation_deg, 1),
            "target_elevation_deg": a.desired_elevation_deg.map(|deg| round(deg, 1)),
            "good_elevation_range_deg":
                [round(a.lowest_good_elevation_deg, 1), round(a.highest_good_elevation_deg, 1)],
            "angle_from_exact_target_deg": round(a.pointing_error_deg, 1),
            "tilt_deg": round(a.tilt_deg, 1),
        }))
    }

    pub fn history(&mut self) -> Answer {
        let held = self.store.lock()?;
        let history = self.dish(&held, Read::DishHistory, Kept::History)?;
        let samples = telemetry::decode_history_window(&history, now_ms() as f64).samples;
        if samples.is_empty() {
            return Err("The dish sent no history.".into());
        }
        let count = samples.len() as f64;
        let spread = |values: Vec<f64>, places: i32| {
            let Some(middle) = median(&values) else {
                return Value::Null;
            };
            json!({
                "average": round(values.iter().sum::<f64>() / values.len() as f64, places),
                "median": round(middle, places),
                "highest": round(values.iter().copied().fold(f64::MIN, f64::max), places),
            })
        };
        let of = |get: fn(&telemetry::TelemetrySample) -> f64| {
            samples.iter().map(get).collect::<Vec<_>>()
        };
        let gigabytes = |bps: Vec<f64>| round(bps.iter().sum::<f64>() / 8e9, 3);
        // The dish logs back further than its samples go.
        let mut outages = telemetry::decode_outage_events(&history).unwrap_or_default();
        outages.sort_by(|a, b| b.start_ms.total_cmp(&a.start_ms));
        let outages: Vec<_> = outages
            .iter()
            .take(20)
            .map(|o| json!({ "at": iso(o.start_ms), "seconds": round(o.duration_ms / 1000.0, 1), "cause": o.cause }))
            .collect();
        Ok(json!({
            "minutes_covered": round(count / 60.0, 1),
            "latency_ms": spread(samples.iter().filter_map(|s| s.latency_ms).collect(), 1),
            "packet_loss_percent": round(100.0 * of(|s| s.drop_rate).iter().sum::<f64>() / count, 2),
            "download_mbps_in_use": spread(of(|s| s.downlink_bps / 1e6), 2),
            "upload_mbps_in_use": spread(of(|s| s.uplink_bps / 1e6), 2),
            "downloaded_gb": gigabytes(of(|s| s.downlink_bps)),
            "uploaded_gb": gigabytes(of(|s| s.uplink_bps)),
            "power_watts": spread(of(|s| s.power_w), 1),
            "latest_events": outages,
        }))
    }

    pub fn data_usage(&mut self) -> Answer {
        let held = self.store.lock()?;
        let usage = match self.kept(Kept::Usage) {
            Some(usage) => usage,
            None => {
                let usage = Value::from(self.ask(&held, Account::data_usage)?);
                self.kept
                    .insert(Kept::Usage, (Instant::now(), usage.clone()));
                usage
            }
        };
        let lines = usage.as_array().into_iter().flatten().map(|line| {
            let limit = number(&line["servicePlan"]["usageLimitGB"]).filter(|gb| *gb > 0.0);
            let mut cycles: Vec<_> = line["billingCyclesAnnotated"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let start = |cycle: &Value| cycle["startDate"].as_str().unwrap_or_default().to_owned();
            cycles.sort_by_key(|cycle| std::cmp::Reverse(start(cycle)));
            let cycles: Vec<_> = cycles
                .iter()
                .take(3)
                .map(|cycle| {
                    json!({
                        "from": cycle["startDate"], "to": cycle["endDate"],
                        "used_gb": number(&cycle["totalAmountGB"]).map(|gb| round(gb, 1)),
                    })
                })
                .collect();
            json!({
                "plan_limit_gb": limit,
                // How a home plan with no real limit is written.
                "effectively_unlimited": limit.is_some_and(|gb| gb >= 100_000.0),
                "latest_billing_cycles": cycles,
            })
        });
        Ok(json!({ "service_lines": lines.collect::<Vec<_>>() }))
    }

    /// Start one, if one is due, and record it before the request goes out.
    fn start_speed_test(&mut self) -> Result<(), String> {
        let held = self.store.lock()?;
        let mut tests = self.store.speed_tests()?;
        let now = now_ms();
        tests.retain(|test| started(test) > now - DAY_MS);
        if let Some(last) = tests.last() {
            let wait = started(last) + TEST_GAP_MS - now;
            if wait > 0 {
                let minutes = (wait + MINUTE_MS - 1) / MINUTE_MS;
                return Err(format!(
                    "Speed tests are limited to one every 30 minutes. The next can run in {minutes} min. \
                     The last result is still available."
                ));
            }
        }
        if tests.len() >= TESTS_A_DAY {
            let minutes = (started(&tests[0]) + DAY_MS - now) / MINUTE_MS + 1;
            return Err(format!(
                "Speed tests are limited to {TESTS_A_DAY} a day. The next can run in {minutes} min."
            ));
        }
        // Not from what was kept: the test must go to the router that is there now.
        self.kept.remove(&Kept::Status);
        let router = main_router(&self.dish_status(&held)?)?;
        // Recorded first. A reply that is lost may still have started a test.
        tests.push(json!({ "started_ms": now, "router": router, "seen_running": false }));
        self.store.save_speed_tests(&tests)?;
        let start = self.ask(&held, |account| account.start_speed_test(&router));
        start.map_err(|error| {
            let error = error.replace(&router, "<router>");
            if let Some(test) = tests.last_mut() {
                test["error"] = json!(error);
                let _ = self.store.save_speed_tests(&tests);
            }
            format!("The router did not start the test: {error}")
        })
    }

    /// The latest test, asking the router for its result if that is still to come.
    pub fn speed_test_result(&mut self) -> Answer {
        let held = self.store.lock()?;
        let mut tests = self.store.speed_tests()?;
        let Some(test) = tests.last_mut() else {
            return Err("No speed test has been run in the last day.".into());
        };
        let now = now_ms();
        let waiting = test["result"].is_null() && test["error"].is_null();
        let age = now - started(test);
        if waiting && age > GIVE_UP_ON_TEST_MS {
            test["error"] = json!("The router never reported a result.");
        } else if waiting
            && now - test["asked_ms"].as_i64().unwrap_or(started(test)) >= ASK_ROUTER_EVERY_MS
        {
            test["asked_ms"] = json!(now);
            let router = test["router"].as_str().unwrap_or_default().to_owned();
            match self.ask(&held, |account| {
                account.read(&router, Read::SpeedTestStatus)
            }) {
                // One refusal is an answer. Asking on would only load the router.
                Err(error) => test["error"] = json!(error.replace(&router, "<router>")),
                Ok(reply) => {
                    let status = &reply["status"];
                    let (down, up) = (speeds(&status["down"]), speeds(&status["up"]));
                    if status["running"] == true {
                        test["seen_running"] = json!(true);
                    } else if !down.is_null() || !up.is_null() {
                        test["result"] = json!({ "download": down, "upload": up });
                    }
                }
            }
        }
        let state = match (&test["result"], &test["error"]) {
            (Value::Null, Value::Null) => "running",
            (Value::Null, _) => "failed",
            _ => "finished",
        };
        let answer = json!({
            "state": state,
            "started": iso(started(test) as f64),
            "measured": "between the Starlink router and the internet",
            "result": test["result"],
            // An earlier result looks the same to the router, so own up when unsure.
            "may_be_from_an_earlier_test": state == "finished" && test["seen_running"] != true,
            "error": test["error"],
        });
        self.store.save_speed_tests(&tests)?;
        Ok(answer)
    }
}

fn started(test: &Value) -> i64 {
    test["started_ms"].as_i64().unwrap_or(0)
}

fn median(values: &[f64]) -> Option<f64> {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let middle = sorted.len() / 2;
    let upper = *sorted.get(middle)?;
    Some(if sorted.len() % 2 == 1 {
        upper
    } else {
        (sorted[middle - 1] + upper) / 2.0
    })
}

/// The router sends many readings, some from before it was up to speed.
fn speeds(direction: &Value) -> Value {
    if let Some(error) = direction["err"]
        .as_str()
        .filter(|e| *e != "SPEEDTEST_ERROR_NONE")
    {
        return json!({ "failed": error });
    }
    let listed = direction["throughputsMbps"]
        .as_array()
        .into_iter()
        .flatten();
    let readings: Vec<f64> = listed.filter_map(number).collect();
    let Some(typical) = median(&readings) else {
        return Value::Null;
    };
    json!({
        "typical_mbps": round(typical, 1),
        "best_mbps": round(readings.iter().copied().fold(0.0, f64::max), 1),
        "readings": readings.len(),
    })
}

/// Start a test and wait for it, letting go of the server between looks.
pub fn run_speed_test(starlink: &std::sync::Mutex<Starlink>) -> Answer {
    let lock = || {
        starlink
            .lock()
            .map_err(|_| "the server hit an internal error".to_owned())
    };
    lock()?.start_speed_test()?;
    let began = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(ASK_ROUTER_EVERY_MS as u64 + 100));
        let answer = lock()?.speed_test_result()?;
        if answer["state"] != "running" || began.elapsed() > WAIT_FOR_RESULT {
            return Ok(answer);
        }
    }
}
