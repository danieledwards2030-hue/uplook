//! Per-minute energy and traffic buckets folded from per-second samples.

use crate::telemetry::TelemetrySample;
use jiff::{Timestamp, ToSpan, civil::DateTime, tz::TimeZone};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MinuteBucket {
    /// Epoch seconds at the start of the minute.
    pub minute: i64,
    pub watt_seconds: f64,
    pub samples: f64,
    /// Absent on rows written before data-usage tracking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downlink_bits: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uplink_bits: Option<f64>,
}

/// One archived calendar month: what a store keeps once its minutes age out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonthBucket {
    /// Epoch seconds at the local start of the month.
    pub month: i64,
    pub watt_seconds: f64,
    pub samples: f64,
    pub downlink_bits: f64,
    pub uplink_bits: f64,
}

/// Groups by key, keeping first-seen order.
fn slot<T>(rows: &mut Vec<T>, index: &mut HashMap<i64, usize>, key: i64, new: T) -> usize {
    *index.entry(key).or_insert_with(|| {
        rows.push(new);
        rows.len() - 1
    })
}

/// Per-minute buckets in first-seen order. Each sample stands for one second, so
/// bits per second is also bits transferred.
pub fn fold_samples_to_minutes(samples: &[TelemetrySample]) -> Vec<MinuteBucket> {
    let (mut rows, mut index) = (Vec::new(), HashMap::new());
    for sample in samples {
        let minute = (sample.timestamp_ms / 60_000.0).floor() as i64 * 60;
        let empty = MinuteBucket {
            minute,
            watt_seconds: 0.0,
            samples: 0.0,
            downlink_bits: Some(0.0),
            uplink_bits: Some(0.0),
        };
        let at = slot(&mut rows, &mut index, minute, empty);
        let bucket = &mut rows[at];
        bucket.watt_seconds += sample.power_w;
        *bucket.downlink_bits.get_or_insert(0.0) += sample.downlink_bps;
        *bucket.uplink_bits.get_or_insert(0.0) += sample.uplink_bps;
        bucket.samples += 1.0;
    }
    rows
}

pub fn fold_minutes_to_months(buckets: &[MinuteBucket]) -> Vec<MonthBucket> {
    let (mut rows, mut index) = (Vec::new(), HashMap::new());
    for bucket in buckets {
        let month = month_key_of(bucket.minute);
        let empty = MonthBucket {
            month,
            watt_seconds: 0.0,
            samples: 0.0,
            downlink_bits: 0.0,
            uplink_bits: 0.0,
        };
        let at = slot(&mut rows, &mut index, month, empty);
        let row = &mut rows[at];
        row.watt_seconds += bucket.watt_seconds;
        row.samples += bucket.samples;
        row.downlink_bits += bucket.downlink_bits.unwrap_or(0.0);
        row.uplink_bits += bucket.uplink_bits.unwrap_or(0.0);
    }
    rows
}

/// Local wall-clock time.
fn wall(ms: i64) -> DateTime {
    let at = Timestamp::from_millisecond(ms).unwrap_or_default();
    TimeZone::system().to_datetime(at)
}

/// The instant a wall-clock time names. One that a clock change skips lands as much
/// later as the change skipped, and a repeated one is the first of the two: the
/// same reading JavaScript's `Date` gives.
fn instant_ms(wall_time: DateTime) -> i64 {
    let zoned = TimeZone::system()
        .to_ambiguous_zoned_datetime(wall_time)
        .compatible();
    zoned.map_or(0, |at| at.timestamp().as_millisecond())
}

fn instant_sec(wall_time: DateTime) -> i64 {
    instant_ms(wall_time).div_euclid(1000)
}

/// `setHours(0)`, as the wall-clock time it really lands on: 01:00 on a day that
/// has no midnight. The callers below keep that hour when they change the date, as
/// the original does, because its month keys are in people's saved history.
fn day_start(ms: i64) -> DateTime {
    wall(instant_ms(wall(ms).start_of_day()))
}

/// Local start of the current calendar year.
pub fn start_of_year_sec(now_ms: i64) -> i64 {
    instant_sec(day_start(now_ms).first_of_year())
}

/// The uptime calendar's first day: the Sunday of the week a year back.
pub fn uptime_calendar_start_sec(now_ms: i64) -> i64 {
    let at = day_start(now_ms);
    let back = 364 + i64::from(at.weekday().to_sunday_zero_offset());
    instant_sec(at.saturating_sub(back.days()))
}

/// The oldest minute kept at full detail: the start of the month the uptime
/// calendar begins in.
pub fn minute_retention_start_sec(now_ms: i64) -> i64 {
    instant_sec(wall(uptime_calendar_start_sec(now_ms) * 1000).first_of_month())
}

/// Local start of the calendar month a minute falls in.
pub fn month_key_of(minute_sec: i64) -> i64 {
    instant_sec(day_start(minute_sec * 1000).first_of_month())
}
