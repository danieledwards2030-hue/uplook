//! Answers the validator over stdio. See PROTOCOL.md.

mod logic;
mod wire;

use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::time::Duration;
use uplook_core::{energy_buckets as energy, telemetry as tel};
use uplook_device::{DeviceClient, DeviceError, GrpcWebError, Schema, grpc_web};
use wire::{bytes, from_bytes, from_date, map, plain, undefined};

enum Failure {
    Unsupported,
    Error {
        message: String,
        grpc_status: Option<f64>,
    },
}
type Answer = Result<Value, Failure>;

fn failed(error: impl std::fmt::Display) -> Failure {
    Failure::Error {
        message: error.to_string(),
        grpc_status: None,
    }
}
impl From<GrpcWebError> for Failure {
    fn from(error: GrpcWebError) -> Self {
        Self::Error {
            message: error.to_string(),
            grpc_status: Some(error.grpc_status),
        }
    }
}

impl From<DeviceError> for Failure {
    fn from(error: DeviceError) -> Self {
        match error {
            DeviceError::Grpc(error) => error.into(),
            other => failed(other),
        }
    }
}

struct Args(Vec<Value>);
impl Args {
    /// A plain JSON argument; NaN and friends become the strings proto3 JSON uses.
    fn value(&self, at: usize) -> Value {
        self.0.get(at).cloned().map_or(Value::Null, plain)
    }
    fn present(&self, at: usize) -> Option<Value> {
        self.0
            .get(at)
            .filter(|v| !wire::is_undefined(v))
            .cloned()
            .map(plain)
    }
    fn get<T: DeserializeOwned>(&self, at: usize) -> Result<T, Failure> {
        serde_json::from_value(self.value(at)).map_err(failed)
    }
    fn text(&self, at: usize) -> Result<String, Failure> {
        self.get(at)
    }
}

fn out(value: impl Serialize) -> Answer {
    serde_json::to_value(value).map_err(failed)
}

fn accumulator(args: &Args) -> Answer {
    let script = args.0.first().cloned().unwrap_or_default();
    let retention = script["new"][0]
        .as_f64()
        .ok_or_else(|| failed("no retention"))?;
    let mut held = tel::TelemetryAccumulator::new(retention);
    let mut replies = Vec::new();
    for call in script["calls"].as_array().into_iter().flatten() {
        let input = Args(call[1].as_array().cloned().unwrap_or_default());
        replies.push(match call[0].as_str() {
            Some("seed") => out(held.seed(&input.get::<Vec<_>>(0)?))?,
            Some("ingest") => {
                let window = match input.present(3) {
                    Some(window) => serde_json::from_value(window).map_err(failed)?,
                    None => tel::decode_history_window(&input.value(0), input.get(1)?),
                };
                let router = match input.present(2) {
                    Some(readings) => serde_json::from_value(readings).map_err(failed)?,
                    None => tel::RouterReadings::default(),
                };
                let fresh = held.ingest(window, router);
                json!({ "samples": held.samples(), "fresh": fresh })
            }
            _ => return Err(Failure::Unsupported),
        });
    }
    Ok(Value::Array(replies))
}

fn live(method: &str, args: &Args, schema: &Schema) -> Answer {
    let client = DeviceClient::new(args.text(1)?, schema.clone(), Duration::from_secs(4));
    Ok(match method {
        "getStatus" => client.status()?,
        "getRouterStatus" => client.router_status()?,
        "getHistory" => client.history()?,
        "getWifiHistory" => client.wifi_history()?,
        "getDeviceInfo" => client.device_info()?,
        "getObstructionMap" => client.obstruction_map()?,
        "getLocation" => client.location()?,
        "getWifiClients" => client.wifi_clients()?,
        "getRadioStats" => client.radio_stats()?,
        "getConfig" => client.dish_config()?,
        "getDiagnostics" => client.diagnostics()?,
        "getWifiConfig" => client.wifi_config()?,
        "rawField" => client.call(args.get(2)?, &[])?,
        action => {
            match action {
                "reboot" => client.reboot()?,
                "factoryReset" => client.factory_reset()?,
                "dishFactoryReset" => client.dish_factory_reset()?,
                "stow" => client.stow(args.get(2)?)?,
                "clearObstructionMap" => client.clear_obstruction_map()?,
                _ => return Err(Failure::Unsupported),
            }
            undefined()
        }
    })
}

fn answer(op: &str, args: &Args, schema: &Schema) -> Answer {
    let instant = |at: usize| from_date(args.0.get(at)).ok_or_else(|| failed("not a date"));
    match op {
        "telemetry.canonicalCause" => out(tel::canonical_cause(&args.text(0)?)),
        "telemetry.knownEventKind" => {
            tel::known_event_kind(&args.text(0)?).map_or(Ok(undefined()), out)
        }
        "telemetry.outageEventKind" => out(tel::outage_event_kind(&args.text(0)?)),
        "telemetry.sameOutageEvents" => out(tel::same_outage_events(
            &args.get::<Vec<_>>(0)?,
            &args.get::<Vec<_>>(1)?,
        )),
        "telemetry.decodeHistoryWindow" => {
            out(tel::decode_history_window(&args.value(0), args.get(1)?))
        }
        "telemetry.decodeOutageEvents" => {
            out(tel::decode_outage_events(&args.value(0)).map_err(failed)?)
        }
        "telemetry.decodeWifiHistoryEvents" => {
            out(tel::decode_wifi_history_events(&args.value(0)).map_err(failed)?)
        }
        "telemetry.isStarlinkOutage" => {
            let rates: Vec<f64> = args.0[0]
                .as_array()
                .into_iter()
                .flatten()
                .map(|sample| sample["dropRate"].as_f64().unwrap_or(f64::NAN))
                .collect();
            out(tel::is_starlink_outage(&rates))
        }
        "telemetry.readRouterLatencyMs" => {
            out(tel::read_router_latency_ms(args.present(0).as_ref()))
        }
        "telemetry.readRouterPingSuccessPercent" => out(tel::read_router_ping_success_percent(
            args.present(0).as_ref(),
        )),
        "telemetry.selectFreshSamples" => {
            out(tel::select_fresh_samples(&args.get(0)?, args.get(1)?))
        }
        "telemetry.TelemetryAccumulator" => accumulator(args),

        "energyBuckets.foldSamplesToMinutes" => Ok(map(
            energy::fold_samples_to_minutes(&args.get::<Vec<_>>(0)?),
            |b| b.minute,
        )),
        "energyBuckets.foldMinutesToMonths" => Ok(map(
            energy::fold_minutes_to_months(&args.get::<Vec<_>>(0)?),
            |b| b.month,
        )),
        "energyBuckets.startOfYearSec" => out(energy::start_of_year_sec(instant(0)?)),
        "energyBuckets.uptimeCalendarStartSec" => {
            out(energy::uptime_calendar_start_sec(instant(0)?))
        }
        "energyBuckets.minuteRetentionStartSec" => {
            out(energy::minute_retention_start_sec(instant(0)?))
        }
        "energyBuckets.monthKeyOf" => out(energy::month_key_of(args.get(0)?)),

        "grpcWeb.decodeReply" => {
            let reply = &args.0[0];
            let header = |name: &str| {
                let headers = reply["headers"].as_object()?;
                let found = headers
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(name));
                found
                    .and_then(|(_, value)| value.as_str())
                    .map(str::to_owned)
            };
            let body = from_bytes(&reply["body"]).ok_or_else(|| failed("no body"))?;
            let status = reply["status"].as_u64().unwrap_or(0) as u16;
            Ok(bytes(&grpc_web::decode_reply(status, header, &body)?))
        }
        "device.encodeRequest" => Ok(bytes(
            &schema.encode_request(&args.value(0)).map_err(failed)?,
        )),
        "device.decodeResponse" => {
            let body = args
                .0
                .first()
                .and_then(from_bytes)
                .ok_or_else(|| failed("no bytes"))?;
            schema.decode_response(&body).map_err(failed)
        }
        _ => match op.strip_prefix("live.") {
            Some(method) => live(method, args, schema),
            None => logic::answer(op, args),
        },
    }
}

fn main() -> std::io::Result<()> {
    let schema = Schema::bundled();
    let mut stdout = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = serde_json::from_str(&line).unwrap_or_default();
        let args = Args(request["args"].as_array().cloned().unwrap_or_default());
        let op = request["op"].as_str().unwrap_or_default();
        let id = &request["id"];
        let reply = match answer(op, &args, &schema) {
            Ok(value) => json!({ "id": id, "ok": value }),
            Err(Failure::Unsupported) => json!({ "id": id, "err": { "kind": "unsupported" } }),
            Err(Failure::Error {
                message,
                grpc_status,
            }) => {
                let mut err = json!({ "kind": "error", "message": message });
                if let Some(status) = grpc_status {
                    err["grpcStatus"] = wire::number(status);
                }
                json!({ "id": id, "err": err })
            }
        };
        writeln!(stdout, "{reply}")?;
        stdout.flush()?;
    }
    Ok(())
}
