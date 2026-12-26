//! The uptime calendar: a grade for each day, and figures for the last thirty.

use crate::postmortem::{OutageReport, OutageSource};
use serde::{Deserialize, Serialize};

pub const STATS_DAYS: usize = 30;
const GOOD_LIMIT_MS: f64 = 60_000.0;
const DEGRADED_LIMIT_MS: f64 = 10.0 * 60_000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DayQuality {
    None,
    NoHistory,
    Unreachable,
    Perfect,
    Good,
    Degraded,
    Poor,
}

/// One day of recorder coverage; `t` is epoch seconds at its start.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverageDay {
    pub t: f64,
    pub sampled_seconds: f64,
    pub expected_seconds: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UptimeDay {
    pub start_ms: f64,
    pub end_ms: f64,
    pub recorded_ms: f64,
    pub outage_ms: f64,
    pub outage_count: u32,
    pub unreachable_ms: f64,
    pub quality: DayQuality,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UptimeSummary {
    pub days: Vec<UptimeDay>,
    pub stats_from_ms: Option<f64>,
    pub uptime_fraction: Option<f64>,
    pub outage_count: u32,
    pub outage_ms: f64,
    /// Mean time between failures, and to recover from one.
    pub mtbf_ms: Option<f64>,
    pub mttr_ms: Option<f64>,
    pub unreachable_ms: f64,
}

type Span = (f64, f64);

fn overlap_ms(a: Span, b: Span) -> f64 {
    (a.1.min(b.1) - a.0.max(b.0)).max(0.0)
}

/// Only the part of a silence the recorder was awake for counts.
fn counted_span(report: &OutageReport) -> Span {
    let watched = report.end_ms - report.watched_ms.unwrap_or(0.0);
    (report.start_ms.max(watched), report.end_ms)
}

/// Whether Starlink was at fault: a dish that was booting, asleep or stowed was not
/// having an outage.
pub fn is_outage(report: &OutageReport) -> bool {
    report.source == OutageSource::StarlinkOutage
        && !matches!(
            report.cause.as_deref(),
            Some("BOOTING" | "SLEEPING" | "STOWED")
        )
}

fn quality_of(known: bool, recorded_ms: f64, outage_ms: f64, unreachable_ms: f64) -> DayQuality {
    match () {
        () if !known => DayQuality::NoHistory,
        () if outage_ms == 0.0 && recorded_ms > 0.0 => DayQuality::Perfect,
        () if outage_ms == 0.0 && unreachable_ms > 0.0 => DayQuality::Unreachable,
        () if outage_ms == 0.0 => DayQuality::None,
        () if outage_ms < GOOD_LIMIT_MS => DayQuality::Good,
        () if outage_ms <= DEGRADED_LIMIT_MS => DayQuality::Degraded,
        () => DayQuality::Poor,
    }
}

/// How much of the spans falls inside one, and how many of them do.
fn within(spans: &[Span], span: Span) -> (f64, u32) {
    let shares = spans.iter().map(|held| overlap_ms(*held, span));
    shares
        .filter(|share| *share != 0.0)
        .fold((0.0, 0), |(sum, count), share| (sum + share, count + 1))
}

pub fn build_uptime_summary(
    reports: &[OutageReport],
    coverage: &[CoverageDay],
    history_since_ms: f64,
) -> UptimeSummary {
    let outages: Vec<Span> = reports
        .iter()
        .filter(|report| is_outage(report))
        .map(|report| (report.start_ms, report.end_ms))
        .collect();
    let silences: Vec<Span> = reports
        .iter()
        .filter(|report| report.source == OutageSource::DishUnreachable)
        .map(counted_span)
        .collect();
    let mut coverage = coverage.to_vec();
    coverage.sort_by(|a, b| a.t.total_cmp(&b.t));
    let days: Vec<UptimeDay> = coverage
        .iter()
        .map(|day| {
            let start_ms = day.t * 1000.0;
            let end_ms = start_ms + day.expected_seconds * 1000.0;
            let recorded_ms = day.sampled_seconds * 1000.0;
            let (outage_ms, outage_count) = within(&outages, (start_ms, end_ms));
            let (unreachable_ms, _) = within(&silences, (start_ms, end_ms));
            let known = end_ms > history_since_ms;
            UptimeDay {
                start_ms,
                end_ms,
                recorded_ms,
                outage_ms,
                outage_count,
                unreachable_ms,
                quality: quality_of(known, recorded_ms, outage_ms, unreachable_ms),
            }
        })
        .collect();

    let recent = &days[days.len().saturating_sub(STATS_DAYS)..];
    let counted: Vec<_> = recent
        .iter()
        .filter(|day| day.quality != DayQuality::NoHistory)
        .collect();
    let (Some(first), Some(last)) = (counted.first(), counted.last()) else {
        return UptimeSummary {
            days,
            ..Default::default()
        };
    };
    let span = (first.start_ms.max(history_since_ms), last.end_ms);
    let recorded_ms: f64 = counted.iter().map(|day| day.recorded_ms).sum();
    let (outage_ms, outage_count) = within(&outages, span);
    let up_ms = (recorded_ms - outage_ms).max(0.0);
    let per_outage = |ms: f64| (outage_count > 0).then(|| ms / f64::from(outage_count));
    UptimeSummary {
        stats_from_ms: Some(span.0),
        uptime_fraction: (recorded_ms > 0.0).then_some(up_ms / recorded_ms),
        outage_count,
        outage_ms,
        mtbf_ms: per_outage(up_ms),
        mttr_ms: per_outage(outage_ms),
        unreachable_ms: within(&silences, span).0,
        days,
    }
}

/// A moment safely inside the day, for naming it.
pub fn day_noon_ms(start_ms: f64) -> f64 {
    start_ms + 12.0 * 3_600_000.0
}

pub fn reports_on_day(reports: &[OutageReport], start_ms: f64, end_ms: f64) -> Vec<&OutageReport> {
    let mut found: Vec<_> = reports
        .iter()
        .filter(|report| overlap_ms((report.start_ms, report.end_ms), (start_ms, end_ms)) > 0.0)
        .collect();
    found.sort_by(|a, b| a.start_ms.total_cmp(&b.start_ms));
    found
}
