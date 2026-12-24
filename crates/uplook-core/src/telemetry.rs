//! Decoding of the dish's telemetry ring buffer into an absolute-time series, and
//! an accumulator that stitches polls into a longer window than the dish keeps.
//!
//! Replies stay as proto3 JSON (`serde_json::Value`): fields the firmware omits are
//! absent, 64-bit integers are strings, and NaN is the string "NaN".

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// Older history files hold nulls where nothing was read.
fn null_as_zero<'de, D: Deserializer<'de>>(input: D) -> Result<f64, D::Error> {
    Ok(Option::deserialize(input)?.unwrap_or(0.0))
}

fn unread() -> f64 {
    f64::NAN
}

/// For a rate that is averaged, where zero would claim a perfect second.
fn null_as_unread<'de, D: Deserializer<'de>>(input: D) -> Result<f64, D::Error> {
    Ok(Option::deserialize(input)?.unwrap_or_else(unread))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelemetrySample {
    pub timestamp_ms: f64,
    pub latency_ms: Option<f64>,
    /// NaN on old rows where it was not read.
    #[serde(default = "unread", deserialize_with = "null_as_unread")]
    pub drop_rate: f64,
    #[serde(default, deserialize_with = "null_as_zero")]
    pub downlink_bps: f64,
    #[serde(default, deserialize_with = "null_as_zero")]
    pub uplink_bps: f64,
    #[serde(default, deserialize_with = "null_as_zero")]
    pub power_w: f64,
    /// The router's own ping. Null wherever nothing was sampling, never carried forward.
    pub router_latency_ms: Option<f64>,
    /// From get_status's popPingDropRate5m. NEVER from get_ping (1009).
    pub router_ping_success_percent: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Advisory,
    Warning,
    Critical,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BandSwitch {
    pub client_id: f64,
    pub from_band: String,
    pub to_band: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutageEvent {
    pub start_ms: f64,
    pub duration_ms: f64,
    /// The raw firmware enum; made readable only at display.
    pub cause: String,
    pub severity: Severity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub band_switch: Option<BandSwitch>,
}

/// `outages[]` counts from the GPS epoch without leap seconds; `eventLog` is Unix.
const GPS_TO_UNIX_OFFSET_NS: i128 = (315_964_800 - 18) * 1_000_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError(pub String);

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for DecodeError {}

fn int_field(entry: &Value, key: &str) -> Result<i128, DecodeError> {
    match entry.get(key) {
        None | Some(Value::Null) => Ok(0),
        Some(Value::String(text)) if text.trim().is_empty() => Ok(0),
        Some(Value::String(text)) => text
            .trim()
            .parse()
            .map_err(|_| DecodeError(format!("{key} is not an integer: {text}"))),
        Some(Value::Number(n)) => n
            .as_i64()
            .map(i128::from)
            .ok_or_else(|| DecodeError(format!("{key} is not an integer: {n}"))),
        Some(_) => Err(DecodeError(format!("{key} is not an integer"))),
    }
}

/// Reduce a raw enum, or a label an older build already made readable, to one token.
pub fn canonical_cause(cause: &str) -> String {
    let upper = cause.trim().to_uppercase();
    let mut token = String::with_capacity(upper.len());
    let mut in_gap = false;
    for c in upper.chars() {
        if c.is_whitespace() || c == '\u{feff}' || c == '-' {
            if !in_gap {
                token.push('_');
            }
            in_gap = true;
        } else {
            token.push(c);
            in_gap = false;
        }
    }
    let mut rest = token.as_str();
    for prefix in ["EVENT_REASON_", "OUTAGE_", "UT_ALERT_"] {
        rest = rest.strip_prefix(prefix).unwrap_or(rest);
    }
    rest.to_owned()
}

/// What happened, as opposed to what raised it. Only `Outage` earns a red band.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EventKind {
    Outage,
    Degraded,
    Info,
}

/// The catalogued kind, or `None` for a cause the catalogue does not know.
pub fn known_event_kind(cause: &str) -> Option<EventKind> {
    Some(match canonical_cause(cause).as_str() {
        "NO_PINGS"
        | "NO_DOWNLINK"
        | "NO_SATS"
        | "NO_SCHEDULE"
        | "UNKNOWN"
        | "OBSTRUCTED"
        | "THERMAL_SHUTDOWN"
        | "RAIN_SNR_PERSISTENTLY_LOW"
        | "WEAK_SIGNAL_FROM_WEATHER"
        | "BOOTING"
        | "SKY_SEARCH"
        | "ACTUATOR_ACTIVITY"
        | "STOWED"
        | "SLEEPING"
        | "CABLE_TEST"
        | "INHIBIT_RF"
        | "ETH_NO_LINK" => EventKind::Outage,
        "ROUTER_POP_IPV4_PING_DROP"
        | "ROUTER_POP_IPV6_PING_DROP"
        | "ROUTER_DISH_PING_DROP"
        | "HIGH_DOWNLINK_PACKET_LOSS" => EventKind::Degraded,
        "ROUTER_POWER_CYCLE"
        | "CLIENT_SWITCHING_BAND"
        | "CLIENT_SWITCHING_UPSTREAM_MAC"
        | "ROUTER_PUBLIC_IPV4_CHANGE" => EventKind::Info,
        _ => return None,
    })
}

/// An unknown cause is an outage only where the firmware's own namespace says so.
pub fn outage_event_kind(cause: &str) -> EventKind {
    known_event_kind(cause).unwrap_or(
        if cause.starts_with("EVENT_REASON_OUTAGE_") || cause.starts_with("OUTAGE_") {
            EventKind::Outage
        } else {
            EventKind::Info
        },
    )
}

pub fn same_outage_events(a: &[OutageEvent], b: &[OutageEvent]) -> bool {
    a == b
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryWindow {
    pub samples: Vec<TelemetrySample>,
    /// Samples the dish has written since boot.
    pub newest_counter: f64,
}

fn series<'a>(history: &'a Value, key: &str) -> &'a [Value] {
    history
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Unroll the ring buffer. Absolute counter `c` lives at index `c % length`, one
/// sample a second, and the newest is pinned to `now_ms`.
pub fn decode_history_window(history: &Value, now_ms: f64) -> HistoryWindow {
    let newest_counter = match history.get("current") {
        Some(Value::String(text)) => text.trim().parse().unwrap_or(f64::NAN),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        _ => 0.0,
    };
    let latencies = series(history, "popPingLatencyMs");
    let length = latencies.len();
    if length == 0 || newest_counter == 0.0 || !newest_counter.is_finite() {
        return HistoryWindow {
            samples: Vec::new(),
            newest_counter,
        };
    }
    let drops = series(history, "popPingDropRate");
    let down = series(history, "downlinkThroughputBps");
    let up = series(history, "uplinkThroughputBps");
    let power = series(history, "powerIn");
    let reading =
        |values: &[Value], at: usize| values.get(at).and_then(Value::as_f64).unwrap_or(0.0);

    let newest = newest_counter as u64;
    let count = newest.min(length as u64);
    let samples = (0..count)
        .map(|i| {
            let at = ((newest - count + i) % length as u64) as usize;
            TelemetrySample {
                timestamp_ms: now_ms - (count - 1 - i) as f64 * 1000.0,
                latency_ms: latencies[at]
                    .as_f64()
                    .filter(|ms| ms.is_finite() && *ms > 0.0),
                drop_rate: reading(drops, at),
                downlink_bps: reading(down, at),
                uplink_bps: reading(up, at),
                power_w: reading(power, at),
                router_latency_ms: None,
                router_ping_success_percent: None,
            }
        })
        .collect();
    HistoryWindow {
        samples,
        newest_counter,
    }
}

fn decode_band_switch(metadata: Option<&Value>) -> Option<BandSwitch> {
    let metadata = metadata?;
    let band = |key: &str| {
        metadata
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Some(BandSwitch {
        client_id: metadata.get("clientId")?.as_f64()?,
        from_band: band("fromBand")?,
        to_band: band("toBand")?,
    })
}

fn text(entry: &Value, key: &str) -> String {
    entry
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn decode_event_log(events: &[Value]) -> Result<Vec<OutageEvent>, DecodeError> {
    events
        .iter()
        .map(|event| {
            Ok(OutageEvent {
                start_ms: (int_field(event, "startTimestampNs")? / 1_000_000) as f64,
                duration_ms: (int_field(event, "durationNs")? / 1_000_000) as f64,
                cause: text(event, "reason"),
                severity: match event.get("severity").and_then(Value::as_str) {
                    Some("EVENT_SEVERITY_CRITICAL") => Severity::Critical,
                    Some("EVENT_SEVERITY_WARNING") => Severity::Warning,
                    _ => Severity::Advisory,
                },
                band_switch: decode_band_switch(event.get("clientSwitchingBandMetadata")),
            })
        })
        .collect()
}

fn event_log(history: &Value) -> &[Value] {
    history
        .get("eventLog")
        .map_or(&[], |log| series(log, "events"))
}

/// The dish's events, or its older `outages` list where the event log is empty.
pub fn decode_outage_events(history: &Value) -> Result<Vec<OutageEvent>, DecodeError> {
    let events = event_log(history);
    if !events.is_empty() {
        return decode_event_log(events);
    }
    series(history, "outages")
        .iter()
        .map(|outage| {
            let start = int_field(outage, "startTimestampNs")? + GPS_TO_UNIX_OFFSET_NS;
            Ok(OutageEvent {
                start_ms: (start / 1_000_000) as f64,
                duration_ms: (int_field(outage, "durationNs")? / 1_000_000) as f64,
                cause: text(outage, "cause"),
                severity: Severity::Warning,
                band_switch: None,
            })
        })
        .collect()
}

pub fn decode_wifi_history_events(history: &Value) -> Result<Vec<OutageEvent>, DecodeError> {
    decode_event_log(event_log(history))
}

/// Consecutive fully dropped seconds that make an outage rather than a handover.
pub const OUTAGE_SAMPLE_RUN: usize = 8;

/// Takes the drop rates of the recent samples, oldest first.
pub fn is_starlink_outage(drop_rates: &[f64]) -> bool {
    drop_rates.len() >= OUTAGE_SAMPLE_RUN
        && drop_rates[drop_rates.len() - OUTAGE_SAMPLE_RUN..]
            .iter()
            .all(|rate| *rate >= 1.0)
}

pub fn read_router_latency_ms(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|ms| ms.is_finite() && *ms > 0.0)
}

/// Call only with a reply in hand: absent is proto3's zero, so no drops at all.
pub fn read_router_ping_success_percent(drop_rate_5m: Option<&Value>) -> Option<f64> {
    let Some(value) = drop_rate_5m else {
        return Some(100.0);
    };
    value
        .as_f64()
        .filter(|rate| (0.0..=1.0).contains(rate))
        .map(|rate| (1.0 - rate) * 100.0)
}

/// How far a consumer has already read the dish's sample counter.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SampleCursor {
    /// 0 means unknown.
    pub counter: f64,
    pub newest_sample_ms: f64,
}

/// The samples in this window not recorded yet: by counter when it can be trusted,
/// by timestamp after a reboot or a restore. The one place that decides "new".
pub fn select_fresh_samples(window: &HistoryWindow, cursor: SampleCursor) -> Vec<TelemetrySample> {
    let samples = &window.samples;
    let trusted = cursor.counter > 0.0 && window.newest_counter >= cursor.counter;
    if !trusted {
        if cursor.newest_sample_ms == 0.0 {
            return samples.clone();
        }
        // 500 ms absorbs jitter in stamped times across overlapping polls.
        let after = cursor.newest_sample_ms + 500.0;
        return samples
            .iter()
            .filter(|s| s.timestamp_ms > after)
            .cloned()
            .collect();
    }
    let fresh = (window.newest_counter - cursor.counter).min(samples.len() as f64) as usize;
    samples[samples.len() - fresh..].to_vec()
}

/// Readings the router reports live, which no ring buffer can replay.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RouterReadings {
    pub latency_ms: Option<f64>,
    pub ping_success_percent: Option<f64>,
}

/// One continuous series holding a fixed span of clock, silences included.
#[derive(Debug, Clone)]
pub struct TelemetryAccumulator {
    samples: Vec<TelemetrySample>,
    newest_counter: f64,
    retention_ms: f64,
}

impl TelemetryAccumulator {
    pub fn new(retention_ms: f64) -> Self {
        Self {
            samples: Vec::new(),
            newest_counter: 0.0,
            retention_ms,
        }
    }

    pub fn samples(&self) -> &[TelemetrySample] {
        &self.samples
    }

    /// Measured back from the newest sample held, not from now: a restored buffer
    /// is entirely in the past and would otherwise empty itself.
    fn trim(&mut self) {
        let Some(newest) = self.samples.last() else {
            return;
        };
        let cutoff = newest.timestamp_ms - self.retention_ms;
        if let Some(first) = self.samples.iter().position(|s| s.timestamp_ms >= cutoff) {
            self.samples.drain(..first);
        }
    }

    /// Backfill with persisted samples. Does nothing once there is live data.
    pub fn seed(&mut self, persisted: &[TelemetrySample]) -> &[TelemetrySample] {
        if self.samples.is_empty() && !persisted.is_empty() {
            self.samples = persisted.to_vec();
            self.trim();
        }
        &self.samples
    }

    /// Append what this poll added, stamped with the router's latest readings, and
    /// return just those samples.
    pub fn ingest(
        &mut self,
        window: HistoryWindow,
        router: RouterReadings,
    ) -> Vec<TelemetrySample> {
        if window.samples.is_empty() {
            return Vec::new();
        }
        let cursor = SampleCursor {
            counter: self.newest_counter,
            newest_sample_ms: self.samples.last().map_or(0.0, |s| s.timestamp_ms),
        };
        let mut fresh = select_fresh_samples(&window, cursor);
        for sample in &mut fresh {
            sample.router_latency_ms = router.latency_ms.or(sample.router_latency_ms);
            sample.router_ping_success_percent = router
                .ping_success_percent
                .or(sample.router_ping_success_percent);
        }
        self.samples.extend_from_slice(&fresh);
        self.newest_counter = window.newest_counter;
        self.trim();
        fresh
    }
}
