//! Reports on past outages: what the link looked like just before each one.

use crate::alert_definitions::THERMAL_ALERT_KEYS;
use crate::energy_buckets::MinuteBucket;
use crate::number::{self, mean};
use crate::telemetry::{
    EventKind, OutageEvent, TelemetrySample, canonical_cause, outage_event_kind,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const BEFORE_WINDOW_MS: f64 = 5.0 * 60_000.0;
pub const MATCH_TOLERANCE_MS: f64 = 30_000.0;
pub const HEATER_ALERT_KEY: &str = "isHeating";
const DAY_MS: f64 = 24.0 * 3_600_000.0;
const DEFAULT_WINDOW_DAYS: f64 = 30.0;
pub const REPORT_RETENTION_DAYS: f64 = 371.0;
pub const REPORT_RETENTION_MS: f64 = REPORT_RETENTION_DAYS * DAY_MS;
/// Fewer seconds of samples than this say less than the minute buckets do.
const MIN_SAMPLE_COVERAGE_SECONDS: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OutageSource {
    StarlinkOutage,
    DishUnreachable,
}

impl OutageSource {
    /// The system alert that reports this kind of outage.
    pub fn alert_key(self) -> &'static str {
        match self {
            Self::StarlinkOutage => "starlinkOutage",
            Self::DishUnreachable => "dishUnreachable",
        }
    }

    pub fn from_alert_key(key: &str) -> Option<Self> {
        [Self::StarlinkOutage, Self::DishUnreachable]
            .into_iter()
            .find(|source| source.alert_key() == key)
    }
}

/// Reports written before this was tracked mean about a month is already known.
pub fn initial_history_since_ms(now_ms: f64, has_reports: bool) -> f64 {
    if has_reports {
        now_ms - DEFAULT_WINDOW_DAYS * DAY_MS
    } else {
        now_ms
    }
}

pub fn report_window_ms(days: Option<&str>) -> f64 {
    let days = days.map_or(f64::NAN, number::parse);
    if !days.is_finite() || days <= 0.0 {
        return DEFAULT_WINDOW_DAYS * DAY_MS;
    }
    days.min(REPORT_RETENTION_DAYS) * DAY_MS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BeforeDropSource {
    Samples,
    MinuteBuckets,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BeforeDrop {
    pub window_start_ms: f64,
    pub window_end_ms: f64,
    pub coverage_seconds: f64,
    pub latency_avg_ms: Option<f64>,
    pub downlink_avg_bps: Option<f64>,
    pub uplink_avg_bps: Option<f64>,
    pub drop_rate_avg: Option<f64>,
    pub heater_active: bool,
    pub source: BeforeDropSource,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertEpisode {
    pub alert_key: String,
    pub start_ms: f64,
    /// None while it is still going.
    pub end_ms: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutageReport {
    pub id: String,
    pub source: OutageSource,
    pub start_ms: f64,
    pub end_ms: f64,
    pub duration_ms: f64,
    pub cause: Option<String>,
    pub before_drop: BeforeDrop,
    pub thermal: Vec<AlertEpisode>,
    pub generated_at_ms: f64,
    /// How much of a silence the recorder was awake for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watched_ms: Option<f64>,
}

/// A run of unanswered dish checks.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchedSilence {
    pub last_failed_ms: f64,
    pub watched_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DishCheck {
    pub silence: Option<WatchedSilence>,
    /// Set by the answer that ends a silence.
    pub ended_watched_ms: Option<f64>,
}

/// Counts time spent asleep as at most one gap, so a closed laptop does not turn a
/// short silence into a long one.
pub fn fold_dish_check(
    silence: Option<WatchedSilence>,
    answered: bool,
    at_ms: f64,
    max_gap_ms: f64,
) -> DishCheck {
    let watched = silence
        .map(|held| held.watched_ms + (at_ms - held.last_failed_ms).max(0.0).min(max_gap_ms));
    if answered {
        return DishCheck {
            silence: None,
            ended_watched_ms: watched,
        };
    }
    DishCheck {
        silence: Some(WatchedSilence {
            last_failed_ms: at_ms,
            watched_ms: watched.unwrap_or(0.0),
        }),
        ended_watched_ms: None,
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutageReportInput {
    pub source: OutageSource,
    pub start_ms: f64,
    pub end_ms: f64,
    pub dish_events: Vec<OutageEvent>,
    pub samples: Vec<TelemetrySample>,
    pub minute_buckets: Vec<MinuteBucket>,
    pub dish_alerts: Vec<AlertEpisode>,
    pub generated_at_ms: f64,
    #[serde(default)]
    pub watched_ms: Option<f64>,
}

fn overlaps(a: (f64, f64), b: (f64, f64), tolerance: f64) -> bool {
    a.0 - tolerance <= b.1 && b.0 - tolerance <= a.1
}

fn is_outage_near(event: &OutageEvent, span: (f64, f64)) -> bool {
    let lasted = (event.start_ms, event.start_ms + event.duration_ms.max(0.0));
    outage_event_kind(&event.cause) == EventKind::Outage
        && overlaps(lasted, span, MATCH_TOLERANCE_MS)
}

/// The alert fires a few dropped seconds late; this walks back to the first one.
pub fn outage_start_ms(
    source: OutageSource,
    episode_start_ms: f64,
    samples: &[TelemetrySample],
) -> f64 {
    if source != OutageSource::StarlinkOutage {
        return episode_start_ms;
    }
    samples
        .iter()
        .rev()
        .skip_while(|sample| sample.timestamp_ms > episode_start_ms)
        .filter(|sample| sample.timestamp_ms <= episode_start_ms)
        .take_while(|sample| sample.drop_rate >= 1.0)
        .last()
        .map_or(episode_start_ms, |sample| sample.timestamp_ms)
}

fn before_drop(input: &OutageReportInput, start_ms: f64, heater_active: bool) -> BeforeDrop {
    let window_start_ms = start_ms - BEFORE_WINDOW_MS;
    let blank = BeforeDrop {
        window_start_ms,
        window_end_ms: start_ms,
        coverage_seconds: 0.0,
        latency_avg_ms: None,
        downlink_avg_bps: None,
        uplink_avg_bps: None,
        drop_rate_avg: None,
        heater_active,
        source: BeforeDropSource::Samples,
    };
    let samples: Vec<_> = input
        .samples
        .iter()
        .filter(|sample| sample.timestamp_ms >= window_start_ms && sample.timestamp_ms < start_ms)
        .collect();
    if samples.len() >= MIN_SAMPLE_COVERAGE_SECONDS {
        return BeforeDrop {
            coverage_seconds: samples.len() as f64,
            latency_avg_ms: mean(samples.iter().filter_map(|sample| sample.latency_ms)),
            downlink_avg_bps: mean(samples.iter().map(|sample| sample.downlink_bps)),
            uplink_avg_bps: mean(samples.iter().map(|sample| sample.uplink_bps)),
            drop_rate_avg: mean(
                samples
                    .iter()
                    .map(|sample| sample.drop_rate)
                    .filter(|rate| rate.is_finite()),
            ),
            ..blank
        };
    }
    // The minute the drop began in holds the drop itself, so it is left out.
    let drop_minute = (start_ms / 60_000.0).floor() * 60.0;
    let (mut seconds, mut down, mut up) = (0.0, 0.0, 0.0);
    for bucket in &input.minute_buckets {
        let minute = bucket.minute as f64;
        if minute >= window_start_ms / 1000.0 && minute < drop_minute {
            seconds += bucket.samples;
            down += bucket.downlink_bits.unwrap_or(0.0);
            up += bucket.uplink_bits.unwrap_or(0.0);
        }
    }
    BeforeDrop {
        coverage_seconds: seconds,
        downlink_avg_bps: (seconds > 0.0).then_some(down / seconds),
        uplink_avg_bps: (seconds > 0.0).then_some(up / seconds),
        source: BeforeDropSource::MinuteBuckets,
        ..blank
    }
}

pub fn build_outage_report(input: &OutageReportInput) -> OutageReport {
    let &OutageReportInput {
        source,
        end_ms,
        generated_at_ms,
        ..
    } = input;
    let start_ms = outage_start_ms(source, input.start_ms, &input.samples);
    let window_start_ms = start_ms - BEFORE_WINDOW_MS;
    let during = |episode: &&AlertEpisode, until: f64| {
        let end = episode.end_ms.unwrap_or(generated_at_ms);
        overlaps((episode.start_ms, end), (window_start_ms, until), 0.0)
    };
    let heater_active = input
        .dish_alerts
        .iter()
        .any(|episode| episode.alert_key == HEATER_ALERT_KEY && during(&episode, start_ms));
    let cause = input
        .dish_events
        .iter()
        .filter(|event| is_outage_near(event, (start_ms, end_ms)))
        .min_by(|a, b| {
            let distance = |event: &OutageEvent| (event.start_ms - start_ms).abs();
            distance(a).total_cmp(&distance(b))
        })
        .map(|event| canonical_cause(&event.cause));
    let watched_ms = input
        .watched_ms
        .filter(|_| source == OutageSource::DishUnreachable)
        .map(|watched| watched.min(end_ms - input.start_ms));
    OutageReport {
        id: format!("system:{}:{}", source.alert_key(), input.start_ms),
        source,
        start_ms,
        end_ms,
        duration_ms: end_ms - start_ms,
        cause,
        before_drop: before_drop(input, start_ms, heater_active),
        thermal: input
            .dish_alerts
            .iter()
            .filter(|episode| THERMAL_ALERT_KEYS.contains(&episode.alert_key.as_str()))
            .filter(|episode| during(episode, end_ms))
            .cloned()
            .collect(),
        generated_at_ms,
        watched_ms,
    }
}

/// Which report explains which of the dish's own events, by position.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReportAssignment {
    pub by_event: Vec<(usize, usize)>,
    /// Reports no event matched.
    pub unclaimed: Vec<usize>,
}

/// Pairs each report with at most one event, closest starts first.
pub fn assign_reports(reports: &[OutageReport], events: &[OutageEvent]) -> ReportAssignment {
    let mut candidates = Vec::new();
    for (at, report) in reports.iter().enumerate() {
        for (event_at, event) in events.iter().enumerate() {
            if is_outage_near(event, (report.start_ms, report.end_ms)) {
                candidates.push(((report.start_ms - event.start_ms).abs(), at, event_at));
            }
        }
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut assignment = ReportAssignment::default();
    let (mut assigned, mut claimed) = (HashSet::new(), HashSet::new());
    for (_, at, event_at) in candidates {
        let id = reports[at].id.as_str();
        if assigned.contains(id) || claimed.contains(&event_at) {
            continue;
        }
        assigned.insert(id);
        claimed.insert(event_at);
        assignment.by_event.push((event_at, at));
    }
    assignment.unclaimed = (0..reports.len())
        .filter(|at| !assigned.contains(reports[*at].id.as_str()))
        .collect();
    assignment
}
