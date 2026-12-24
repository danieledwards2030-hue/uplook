//! What can a Starlink account say about the dish from anywhere? Signs in, asks for
//! each thing once, and prints what came back. Nothing is stored, and nothing
//! printed identifies the account, the devices or where they are.

use dishy_cloud::{Account, CloudError, Device, DeviceKind, Read, Session, signin};
use serde_json::Value;
use std::io::{BufRead, Write};
use std::time::{Duration, Instant};

type Error = Box<dyn std::error::Error>;

/// Gentle on the router: it is a small box that has rebooted under load.
const SPEED_TEST_EVERY: Duration = Duration::from_secs(5);
const SPEED_TEST_FOR: Duration = Duration::from_secs(75);

fn main() {
    let outcome = run();
    if let Err(error) = &outcome {
        println!("\nStopped: {error}");
    }
    std::process::exit(i32::from(outcome.is_err()));
}

fn run() -> Result<(), Error> {
    println!("Starlink account check\n");
    println!("Sign in to Starlink in the window that opens. It closes by itself.");
    println!("Your login stays in this program's memory and is only ever sent to Starlink.\n");
    let mut account = match std::env::var("STARLINK_CHECK_STAND_IN_PORT") {
        // A stand-in on this machine, with a made-up session.
        Ok(port) => {
            let session = Session::new(vec![("Starlink.Com.Sso".into(), "stand-in".into())]);
            Account::against_local(session, port.parse()?)
        }
        Err(_) => {
            let session = signin::run()?.ok_or("the sign-in window was closed")?;
            if !session.is_signed_in() {
                return Err("that sign-in did not finish".into());
            }
            Account::new(session)
        }
    };

    println!("ACCOUNT TELEMETRY");
    let devices = account.devices()?;
    let count = |kind| devices.iter().filter(|device| device.kind == kind).count();
    line(
        "Equipment",
        format!(
            "{} dish(es), {} router(s)",
            count(DeviceKind::Dish),
            count(DeviceKind::Router)
        ),
    );
    // The one that reported last, in case an old kit is still on the account.
    let newest = |kind: DeviceKind| {
        let of_kind = devices.iter().filter(|device| device.kind == kind);
        of_kind.max_by(|a, b| a.reported_ms.total_cmp(&b.reported_ms))
    };
    let dish = newest(DeviceKind::Dish);
    // A mesh node is a router too. The main one is no hops from itself.
    let main_router =
        |device: &&Device| device.get("WifiHopsFromController").and_then(number) == Some(0.0);
    let router = devices
        .iter()
        .filter(|device| device.kind == DeviceKind::Router)
        .find(main_router)
        .or_else(|| newest(DeviceKind::Router).filter(|_| count(DeviceKind::Router) == 1));

    if let Some(dish) = dish {
        telemetry(dish);
        relayed(&mut account, &dish.id);
    } else {
        println!("\nThe account named no dish, so nothing could be asked of one.");
    }
    println!("\nSPEED TEST");
    match router {
        None => println!("  The account named no main router, so none can be run."),
        Some(router) if router.get("WifiIsBypassed").is_some_and(|v| v == true) => {
            println!("  Your Starlink router is bypassed, so it cannot run one.");
        }
        Some(router) => speed_test(&mut account, &router.id)?,
    }
    println!("\nDone. This output holds no login, IDs or addresses, so it is safe to share.");
    Ok(())
}

fn line(label: &str, value: impl std::fmt::Display) {
    println!("  {label:<26}{value}");
}

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|n| n.is_finite())
}

fn shown(value: Option<f64>, digits: usize, unit: &str) -> String {
    value.map_or("not included".into(), |value| {
        format!("{value:.digits$}{unit}")
    })
}

fn telemetry(dish: &Device) {
    let age = (chrono::Utc::now().timestamp_millis() as f64 - dish.reported_ms) / 1000.0;
    line(
        "Last report",
        if dish.reported_ms > 0.0 {
            format!("{age:.0} s ago")
        } else {
            "unknown".into()
        },
    );
    let of = |column: &str| dish.get(column).and_then(number);
    line(
        "Obstructed time",
        shown(of("ObstructionPercentTime"), 2, "%"),
    );
    line("Signal quality", shown(of("SignalQuality"), 2, ""));
    line("Uptime", shown(of("Uptime").map(|s| s / 3600.0), 1, " h"));
    // Names only. Some of the values say who and where.
    let names: Vec<_> = dish.values.iter().map(|(name, _)| name.as_str()).collect();
    line("Everything it lists", names.join(", "));
}

fn failure(error: &CloudError, id: &str) -> String {
    format!("NO: {}", error.to_string().replace(id, "<device>"))
}

fn relayed(account: &mut Account, id: &str) {
    println!("\nASKED OF THE DISH THROUGH THE ACCOUNT");
    match account.read(id, Read::DishStatus) {
        Err(error) => line("Live status", failure(&error, id)),
        Ok(status) if !status.is_object() => line("Live status", "NO: the reply was empty"),
        Ok(status) => {
            line("Live status", "YES");
            let at = |path: &str| status.pointer(path).and_then(number);
            // proto3 leaves a zero out, so a missing rate is a rate of zero.
            let rate = |path: &str| Some(at(path).unwrap_or(0.0) / 1e6);
            line(
                "  Download now",
                shown(rate("/downlinkThroughputBps"), 1, " Mbps"),
            );
            line(
                "  Upload now",
                shown(rate("/uplinkThroughputBps"), 1, " Mbps"),
            );
            line("  Latency", shown(at("/popPingLatencyMs"), 0, " ms"));
            let lost = at("/obstructionStats/fractionObstructed").unwrap_or(0.0) * 100.0;
            line("  Sky obstructed", format!("{lost:.2}%"));
            alignment(&status["alignmentStats"]);
        }
    }
    match account.read(id, Read::DishHistory) {
        Err(error) => line("Last 15 minutes", failure(&error, id)),
        Ok(history) => {
            let window = dishy_core::telemetry::decode_history_window(&history, 0.0);
            let count = window.samples.len();
            let verdict = if count > 0 { "YES" } else { "NO" };
            line(
                "Last 15 minutes",
                format!("{verdict}: {count} one-second samples"),
            );
        }
    }
    match account.read(id, Read::ObstructionMap) {
        Err(error) => line("Obstruction map", failure(&error, id)),
        Ok(map) => {
            let cells = map["snr"].as_array().map_or(&[][..], Vec::as_slice);
            let mapped = cells
                .iter()
                .filter(|cell| cell.as_f64().is_some_and(|v| v >= 0.0))
                .count();
            let verdict = if cells.is_empty() { "NO" } else { "YES" };
            line(
                "Obstruction map",
                format!("{verdict}: {} cells, {mapped} mapped", cells.len()),
            );
        }
    }
}

fn alignment(stats: &Value) {
    if !stats.is_object() {
        return line("  Alignment", "not included");
    }
    let at = |key: &str| number(&stats[key]).unwrap_or(0.0);
    let show = |label: &str, now: f64, ideal: f64, off: f64| {
        line(
            label,
            format!("{now:.1}° (ideal {ideal:.1}°, off by {off:.1}°)"),
        );
    };
    let (now, ideal) = (at("boresightAzimuthDeg"), at("desiredBoresightAzimuthDeg"));
    // The short way round the compass.
    show(
        "  Direction",
        now,
        ideal,
        ((now - ideal + 540.0).rem_euclid(360.0) - 180.0).abs(),
    );
    let (now, ideal) = (
        at("boresightElevationDeg"),
        at("desiredBoresightElevationDeg"),
    );
    show("  Elevation", now, ideal, (now - ideal).abs());
}

/// The router lists its readings as the test goes, rather than one figure.
fn measured(direction: &Value) -> String {
    let listed = direction["throughputsMbps"]
        .as_array()
        .into_iter()
        .flatten();
    let readings: Vec<f64> = listed.filter_map(number).collect();
    if let Some(error) = direction["err"].as_str() {
        return format!("failed: {error}");
    }
    let Some(last) = readings.last() else {
        return "not reported".into();
    };
    let peak = readings.iter().copied().fold(0.0, f64::max);
    format!(
        "{last:.1} Mbps at the end, {peak:.1} at best ({} readings)",
        readings.len()
    )
}

fn speed_test(account: &mut Account, id: &str) -> Result<(), Error> {
    println!("  This asks your router to test its own connection once. It uses data, possibly");
    println!("  a few hundred MB. A different test request (get_ping) was followed by router");
    println!("  reboots on another kit, so run this only if a brief outage would be all right.");
    print!("  Type yes to run it, or press Enter to skip: ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    if !answer.trim().eq_ignore_ascii_case("yes") {
        println!("  Skipped.");
        return Ok(());
    }
    if let Err(error) = account.start_speed_test(id) {
        line("Start", failure(&error, id));
        return Ok(());
    }
    line("Start", "YES, accepted");
    let (started, mut seen_running) = (Instant::now(), false);
    while started.elapsed() < SPEED_TEST_FOR {
        std::thread::sleep(SPEED_TEST_EVERY);
        let reply = match account.read(id, Read::SpeedTestStatus) {
            Ok(reply) => reply,
            Err(error) => {
                // One refusal is an answer. Asking on would only load the router.
                line("Result", failure(&error, id));
                return Ok(());
            }
        };
        let status = &reply["status"];
        if status["running"] == true {
            seen_running = true;
            continue;
        }
        let has_result = status["down"].is_object() || status["up"].is_object();
        if has_result {
            // An earlier test's result looks the same, so say when that may be it.
            let caveat = if seen_running {
                ""
            } else {
                " (may be from an earlier test)"
            };
            line("Result", format!("YES{caveat}"));
            line("  Download", measured(&status["down"]));
            line("  Upload", measured(&status["up"]));
            return Ok(());
        }
    }
    line(
        "Result",
        if seen_running {
            "NO: it was still running"
        } else {
            "NO: none was reported"
        },
    );
    Ok(())
}
