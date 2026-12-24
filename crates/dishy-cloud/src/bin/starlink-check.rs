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
    // An account can hold several kits. Look at the one that reported last.
    let mut dishes: Vec<_> = devices
        .iter()
        .filter(|d| d.kind == DeviceKind::Dish)
        .collect();
    dishes.sort_by(|a, b| b.reported_ms.total_cmp(&a.reported_ms));
    if dishes.len() > 1 {
        for (index, dish) in dishes.iter().enumerate() {
            let chosen = if index == 0 {
                " (the one checked below)"
            } else {
                ""
            };
            line(
                &format!("Dish {}", index + 1),
                format!("last reported {}{chosen}", reported(dish)),
            );
        }
    }
    let Some(dish) = dishes.first() else {
        println!("\nThe account named no dish, so nothing could be asked of one.");
        return Ok(());
    };
    telemetry(dish);
    let status = relayed(&mut account, &dish.id);

    println!("\nSPEED TEST");
    match main_router(&status) {
        Ok(router) => speed_test(&mut account, &router)?,
        Err(why) => println!("  {why}"),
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

fn reported(dish: &Device) -> String {
    if dish.reported_ms <= 0.0 {
        return "at an unknown time".into();
    }
    let age = (chrono::Utc::now().timestamp_millis() as f64 - dish.reported_ms) / 1000.0;
    match age {
        ..120.0 => format!("{age:.0} s ago"),
        ..7200.0 => format!("{:.0} min ago", age / 60.0),
        ..172_800.0 => format!("{:.0} h ago", age / 3600.0),
        _ => format!("{:.0} days ago", age / 86_400.0),
    }
}

/// The main router on this dish, as the dish itself says. The account may hold other
/// kits, and nothing in its own list says which router goes with which dish.
fn main_router(status: &Value) -> Result<String, &'static str> {
    let routers = status["downstreamRouters"]
        .as_object()
        .into_iter()
        .flatten();
    let fresh_after = chrono::Utc::now().timestamp_millis() as f64 - 60_000.0;
    // Listing a router with no time is itself the dish's word that it is there.
    let fresh = routers.filter(|(_, entry)| {
        number(&entry["lastSeen"]).is_none_or(|ns| ns <= 0.0 || ns / 1e6 > fresh_after)
    });
    let fresh: Vec<_> = fresh.collect();
    if fresh.iter().any(|(_, entry)| entry["role"] == "BYPASSED") {
        return Err("This dish's Starlink router is bypassed, so it cannot run one.");
    }
    let main = fresh
        .iter()
        .find(|(_, entry)| entry["role"] == "CONTROLLER");
    let main = main.ok_or("The dish named no main router of its own, so none can be run.")?;
    Ok(main.0.clone())
}

fn telemetry(dish: &Device) {
    line("Last report", reported(dish));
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

/// Prints what the dish answers, and gives back its status.
fn relayed(account: &mut Account, id: &str) -> Value {
    println!("\nASKED OF THE DISH THROUGH THE ACCOUNT");
    let mut known = Value::Null;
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
            known = status;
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
    known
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
