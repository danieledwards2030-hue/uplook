//! Per-minute energy and traffic buckets folded from per-second samples.

use crate::telemetry::TelemetrySample;
use chrono::{DateTime, Datelike, Days, Local, NaiveDate, TimeZone};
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

fn local(ms: i64) -> DateTime<Local> {
    DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .with_timezone(&Local)
}

/// Local midnight of a date, epoch seconds. Where a clock change skips midnight,
/// the first moment that exists, as JavaScript's `setHours(0)` gives.
pub fn local_midnight_sec(date: NaiveDate) -> i64 {
    let midnight = date.and_hms_opt(0, 0, 0).expect("midnight is a valid time");
    if let Some(at) = Local.from_local_datetime(&midnight).earliest() {
        return at.timestamp();
    }
    // In a gap JavaScript applies the offset in force before it.
    let before = midnight - chrono::TimeDelta::hours(3);
    match Local.from_local_datetime(&before).earliest() {
        Some(at) => at.timestamp() + 3 * 3600,
        None => midnight.and_utc().timestamp(),
    }
}

/// Local start of the current calendar year.
pub fn start_of_year_sec(now_ms: i64) -> i64 {
    let year = local(now_ms).year();
    local_midnight_sec(NaiveDate::from_ymd_opt(year, 1, 1).expect("1 January exists"))
}

/// The uptime calendar's first day: the Sunday of the week a year back.
pub fn uptime_calendar_start_sec(now_ms: i64) -> i64 {
    let today = local(now_ms).date_naive();
    let back = 364 + u64::from(today.weekday().num_days_from_sunday());
    local_midnight_sec(today - Days::new(back))
}

/// The oldest minute kept at full detail: the start of the month the uptime
/// calendar begins in.
pub fn minute_retention_start_sec(now_ms: i64) -> i64 {
    month_key_of(uptime_calendar_start_sec(now_ms))
}

/// Local start of the calendar month a minute falls in.
pub fn month_key_of(minute_sec: i64) -> i64 {
    let date = local(minute_sec * 1000).date_naive();
    local_midnight_sec(date.with_day(1).expect("the 1st exists"))
}
