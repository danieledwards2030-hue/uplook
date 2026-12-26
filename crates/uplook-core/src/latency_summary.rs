//! Latency percentiles, jitter and a letter grade over a range.

use crate::energy_summary::{Coverage, Range};
use crate::latency_buckets::{
    BIN_UPPER_EDGES_MS, LatencyMinuteBucket, LatencyStats, LatencyTotals, OVERFLOW_EDGE_MS,
};
use crate::number::round;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LatencyMetrics {
    pub count: f64,
    pub mean: Option<f64>,
    pub p50: Option<f64>,
    pub p95: Option<f64>,
    pub p99: Option<f64>,
    pub jitter: Option<f64>,
    pub spread: Option<f64>,
    pub drop_pct: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LatencyBar {
    pub t: i64,
    pub expected_seconds: i64,
    pub sampled_seconds: f64,
    pub p95: Option<f64>,
    pub p99: Option<f64>,
    pub jitter: Option<f64>,
    pub drop_pct: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LatencySummary {
    pub range: Range,
    pub coverage: Coverage,
    pub score: f64,
    pub grade: Grade,
    pub dish: LatencyMetrics,
    /// None where the router's own ping was never read.
    pub router: Option<LatencyMetrics>,
    pub buckets: Vec<LatencyBar>,
}

/// Reads a percentile out of a histogram, spreading each bin's count evenly.
pub fn percentile(bins: &[f64], p: f64) -> Option<f64> {
    let total: f64 = bins.iter().sum();
    if total == 0.0 {
        return None;
    }
    let edge = |at: usize| {
        BIN_UPPER_EDGES_MS
            .get(at)
            .copied()
            .unwrap_or(OVERFLOW_EDGE_MS)
    };
    let target = p * total;
    let mut before = 0.0;
    for (at, count) in bins.iter().copied().enumerate() {
        if count > 0.0 && target <= before + count {
            let lower = if at == 0 { 0.0 } else { edge(at - 1) };
            return Some(lower + (target - before) / count * (edge(at) - lower));
        }
        before += count;
    }
    Some(OVERFLOW_EDGE_MS)
}

fn metrics(stats: &LatencyStats, drop_sum: f64, drop_count: f64) -> LatencyMetrics {
    let drop_pct = (drop_count > 0.0).then_some(drop_sum / drop_count * 100.0);
    if stats.count == 0.0 {
        return LatencyMetrics {
            drop_pct,
            ..Default::default()
        };
    }
    let mean = stats.sum_ms / stats.count;
    let variance = (stats.sum_sq_ms / stats.count - mean * mean).max(0.0);
    let [p50, p95, p99] = [0.5, 0.95, 0.99].map(|p| percentile(&stats.bins, p));
    LatencyMetrics {
        count: stats.count,
        mean: Some(mean),
        p50,
        p95,
        p99,
        jitter: Some(variance.sqrt()),
        spread: p99.zip(p50).map(|(high, middle)| high - middle),
        drop_pct,
    }
}

/// 1 at or below `good`, 0 at or above `bad`, straight between.
fn band_score(value: f64, good: f64, bad: f64) -> f64 {
    ((bad - value) / (bad - good)).clamp(0.0, 1.0)
}

/// 0 to 100. Loss that was never measured is not held against the link.
pub fn quality_score(metrics: &LatencyMetrics) -> f64 {
    if metrics.count == 0.0 {
        return 0.0;
    }
    let band =
        |value: Option<f64>, good, bad| value.map_or(0.0, |value| band_score(value, good, bad));
    let latency = band(metrics.p95, 20.0, 250.0);
    let tail = band(metrics.p99, 50.0, 400.0);
    let jitter = band(metrics.jitter, 5.0, 60.0);
    let loss = metrics
        .drop_pct
        .map_or(1.0, |loss| band_score(loss, 0.0, 5.0));
    let score = 100.0 * (0.4 * latency + 0.3 * jitter + 0.2 * tail + 0.1 * loss);
    round(score.clamp(0.0, 100.0))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Grade {
    A,
    B,
    C,
    D,
    F,
}

/// Which of the theme's status colours a grade takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GradeColor {
    Good,
    Warm,
    Critical,
}

impl Grade {
    pub fn for_score(score: f64) -> Self {
        match score {
            s if s >= 90.0 => Self::A,
            s if s >= 75.0 => Self::B,
            s if s >= 60.0 => Self::C,
            s if s >= 40.0 => Self::D,
            _ => Self::F,
        }
    }

    pub fn color(self) -> GradeColor {
        match self {
            Self::A | Self::B => GradeColor::Good,
            Self::C => GradeColor::Warm,
            Self::D | Self::F => GradeColor::Critical,
        }
    }
}

pub fn summarize_latency(
    buckets: &[LatencyMinuteBucket],
    range: Range,
    now_ms: i64,
) -> LatencySummary {
    let (grouping, bounds) = (range.grouping(), range.bounds(now_ms));
    let mut groups: HashMap<i64, LatencyTotals> = HashMap::new();
    let mut all = LatencyTotals::default();
    for bucket in buckets {
        let group = groups.entry(grouping.key_of(bucket.minute)).or_default();
        group.add(&bucket.totals);
        all.add(&bucket.totals);
    }
    let bar = |t| {
        let group = groups.get(&t);
        let read = group.map(|held| metrics(&held.dish, held.drop_sum, held.drop_count));
        let read = read.unwrap_or_default();
        LatencyBar {
            t,
            expected_seconds: grouping.expected_seconds(t, bounds),
            sampled_seconds: group.map_or(0.0, |held| held.samples),
            p95: read.p95,
            p99: read.p99,
            jitter: read.jitter,
            drop_pct: read.drop_pct,
        }
    };
    let dish = metrics(&all.dish, all.drop_sum, all.drop_count);
    let score = quality_score(&dish);
    LatencySummary {
        range,
        coverage: Coverage::of(all.samples, bounds),
        score,
        grade: Grade::for_score(score),
        dish,
        router: (all.router.count > 0.0).then(|| metrics(&all.router, 0.0, 0.0)),
        buckets: grouping.keys_in(bounds).into_iter().map(bar).collect(),
    }
}
