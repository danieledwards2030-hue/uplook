//! Per-minute latency histograms, and the months they are archived into.

use crate::energy_buckets::{month_key_of, slot, start_of_year_sec};
use crate::telemetry::TelemetrySample;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Ten-millisecond bins to 100 ms, then a coarse tail; one more bin holds the rest.
pub const BIN_UPPER_EDGES_MS: [f64; 15] = [
    10.0, 20.0, 30.0, 40.0, 50.0, 60.0, 70.0, 80.0, 90.0, 100.0, 150.0, 200.0, 300.0, 500.0, 1000.0,
];
pub const BIN_COUNT: usize = BIN_UPPER_EDGES_MS.len() + 1;
pub const OVERFLOW_EDGE_MS: f64 = 1000.0;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LatencyStats {
    pub count: f64,
    pub sum_ms: f64,
    pub sum_sq_ms: f64,
    pub min_ms: Option<f64>,
    pub max_ms: Option<f64>,
    pub bins: [f64; BIN_COUNT],
}

pub fn bin_index_for(latency_ms: f64) -> usize {
    BIN_UPPER_EDGES_MS
        .iter()
        .position(|edge| latency_ms < *edge)
        .unwrap_or(BIN_COUNT - 1)
}

fn either(a: Option<f64>, b: Option<f64>, pick: fn(f64, f64) -> f64) -> Option<f64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(pick(a, b)),
        (a, b) => a.or(b),
    }
}

impl LatencyStats {
    /// A missing or zero reading is not a latency.
    fn read(&mut self, latency_ms: Option<f64>) {
        let Some(ms) = latency_ms.filter(|ms| ms.is_finite() && *ms > 0.0) else {
            return;
        };
        self.bins[bin_index_for(ms)] += 1.0;
        self.count += 1.0;
        self.sum_ms += ms;
        self.sum_sq_ms += ms * ms;
        self.min_ms = either(self.min_ms, Some(ms), f64::min);
        self.max_ms = either(self.max_ms, Some(ms), f64::max);
    }

    pub fn add(&mut self, other: &Self) {
        for (bin, more) in self.bins.iter_mut().zip(other.bins) {
            *bin += more;
        }
        self.count += other.count;
        self.sum_ms += other.sum_ms;
        self.sum_sq_ms += other.sum_sq_ms;
        self.min_ms = either(self.min_ms, other.min_ms, f64::min);
        self.max_ms = either(self.max_ms, other.max_ms, f64::max);
    }
}

/// What a minute and a month both hold.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LatencyTotals {
    pub samples: f64,
    pub dish: LatencyStats,
    pub router: LatencyStats,
    pub drop_sum: f64,
    pub drop_count: f64,
}

impl LatencyTotals {
    pub fn add(&mut self, other: &Self) {
        self.samples += other.samples;
        self.dish.add(&other.dish);
        self.router.add(&other.router);
        self.drop_sum += other.drop_sum;
        self.drop_count += other.drop_count;
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LatencyMinuteBucket {
    /// Epoch seconds at the start of the minute.
    pub minute: i64,
    #[serde(flatten)]
    pub totals: LatencyTotals,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LatencyMonthBucket {
    /// Epoch seconds at the local start of the month.
    pub month: i64,
    #[serde(flatten)]
    pub totals: LatencyTotals,
}

/// Per-minute buckets in first-seen order.
pub fn fold_samples_to_minutes(samples: &[TelemetrySample]) -> Vec<LatencyMinuteBucket> {
    let (mut rows, mut index) = (Vec::new(), HashMap::new());
    for sample in samples {
        let minute = (sample.timestamp_ms / 60_000.0).floor() as i64 * 60;
        let empty = LatencyMinuteBucket {
            minute,
            totals: LatencyTotals::default(),
        };
        let at = slot(&mut rows, &mut index, minute, empty);
        let totals = &mut rows[at].totals;
        totals.samples += 1.0;
        totals.dish.read(sample.latency_ms);
        totals.router.read(sample.router_latency_ms);
        if sample.drop_rate.is_finite() {
            totals.drop_sum += sample.drop_rate;
            totals.drop_count += 1.0;
        }
    }
    rows
}

pub fn fold_minutes_to_months(buckets: &[LatencyMinuteBucket]) -> Vec<LatencyMonthBucket> {
    let (mut rows, mut index) = (Vec::new(), HashMap::new());
    for bucket in buckets {
        let month = month_key(bucket.minute);
        let empty = LatencyMonthBucket {
            month,
            totals: LatencyTotals::default(),
        };
        let at = slot(&mut rows, &mut index, month, empty);
        rows[at].totals.add(&bucket.totals);
    }
    rows
}

/// Local start of the calendar month a minute falls in.
pub fn month_key(minute_sec: i64) -> i64 {
    month_key_of(minute_sec)
}

pub fn year_start_sec(now_ms: i64) -> i64 {
    start_of_year_sec(now_ms)
}
