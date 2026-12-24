//! Ranges the history charts cover, and energy and data use summed over them.

use crate::energy_buckets::{MinuteBucket, start_of_year_sec, uptime_calendar_start_sec};
use crate::local_time::{add_days, add_months, day_start, days_since_monday, instant_sec, wall};
use jiff::civil::DateTime;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Range {
    #[serde(rename = "1h")]
    Hour,
    #[serde(rename = "6h")]
    SixHours,
    #[serde(rename = "12h")]
    TwelveHours,
    #[serde(rename = "today")]
    Today,
    /// The last fourteen days, by day.
    #[serde(rename = "day")]
    Days,
    #[serde(rename = "365d")]
    Year,
    #[serde(rename = "week")]
    Weeks,
    #[serde(rename = "month")]
    Months,
}

/// How a range is cut into bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grouping {
    Fixed(i64),
    CalendarDay,
    CalendarWeek,
    CalendarMonth,
}

fn seconds(ms: i64) -> i64 {
    ms.div_euclid(1000)
}

impl Range {
    pub const ALL: [Self; 8] = [
        Self::Hour,
        Self::SixHours,
        Self::TwelveHours,
        Self::Today,
        Self::Days,
        Self::Year,
        Self::Weeks,
        Self::Months,
    ];

    pub fn grouping(self) -> Grouping {
        match self {
            Self::Hour => Grouping::Fixed(300),
            Self::SixHours => Grouping::Fixed(1_800),
            Self::TwelveHours | Self::Today => Grouping::Fixed(3_600),
            Self::Days | Self::Year => Grouping::CalendarDay,
            Self::Weeks => Grouping::CalendarWeek,
            Self::Months => Grouping::CalendarMonth,
        }
    }

    pub fn start_sec(self, now_ms: i64) -> i64 {
        let days_back = |days: i64| instant_sec(add_days(day_start(now_ms), -days));
        match self {
            Self::Hour => seconds(now_ms) - 3_600,
            Self::SixHours => seconds(now_ms) - 6 * 3_600,
            Self::TwelveHours => seconds(now_ms) - 12 * 3_600,
            Self::Today => days_back(0),
            Self::Days => days_back(13),
            Self::Year => uptime_calendar_start_sec(now_ms),
            Self::Weeks => days_back(days_since_monday(day_start(now_ms)) + 11 * 7),
            Self::Months => start_of_year_sec(now_ms),
        }
    }

    pub fn bounds(self, now_ms: i64) -> RangeBounds {
        RangeBounds {
            start_sec: self.start_sec(now_ms),
            end_sec: seconds(now_ms),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RangeBounds {
    pub start_sec: i64,
    pub end_sec: i64,
}

impl Grouping {
    fn floor(self, sec: i64) -> DateTime {
        let day = day_start(sec * 1000);
        match self {
            Self::CalendarWeek => add_days(day, -days_since_monday(day)),
            Self::CalendarMonth => crate::local_time::settle(day.first_of_month()),
            _ => day,
        }
    }

    fn step(self, at: DateTime) -> DateTime {
        match self {
            Self::CalendarWeek => add_days(at, 7),
            Self::CalendarMonth => add_months(at, 1),
            _ => add_days(at, 1),
        }
    }

    /// The bar a moment falls in, named by its start.
    pub fn key_of(self, sec: i64) -> i64 {
        match self {
            Self::Fixed(length) => sec.div_euclid(length) * length,
            _ => instant_sec(self.floor(sec)),
        }
    }

    pub fn next_key(self, key: i64) -> i64 {
        match self {
            Self::Fixed(length) => key + length,
            _ => instant_sec(self.step(wall(key * 1000))),
        }
    }

    pub fn keys_in(self, bounds: RangeBounds) -> Vec<i64> {
        let RangeBounds { start_sec, end_sec } = bounds;
        let mut keys = Vec::new();
        if let Self::Fixed(length) = self {
            let mut key = self.key_of(start_sec);
            while key <= end_sec {
                keys.push(key);
                key += length;
            }
            return keys;
        }
        // Stepping a wall-clock time, not each key, keeps an hour a clock change
        // moved it to, as the stored keys do.
        let mut cursor = self.floor(start_sec);
        while instant_sec(cursor) <= end_sec {
            keys.push(instant_sec(cursor));
            cursor = self.step(cursor);
        }
        keys
    }

    /// How much of a bar lies inside the range.
    pub(crate) fn expected_seconds(self, key: i64, bounds: RangeBounds) -> i64 {
        (self.next_key(key).min(bounds.end_sec) - key.max(bounds.start_sec)).max(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Coverage {
    pub sampled_seconds: f64,
    pub expected_seconds: i64,
    pub fraction: f64,
}

impl Coverage {
    pub(crate) fn of(sampled_seconds: f64, bounds: RangeBounds) -> Self {
        let expected_seconds = (bounds.end_sec - bounds.start_sec).max(1);
        Self {
            sampled_seconds,
            expected_seconds,
            fraction: (sampled_seconds / expected_seconds as f64).min(1.0),
        }
    }
}

/// One bar. The amounts are none where nothing was recorded.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EnergyBar {
    pub t: i64,
    #[serde(rename = "kWh")]
    pub kwh: Option<f64>,
    #[serde(rename = "downGB")]
    pub down_gb: Option<f64>,
    #[serde(rename = "upGB")]
    pub up_gb: Option<f64>,
    #[serde(rename = "sampledSeconds")]
    pub sampled_seconds: f64,
    #[serde(rename = "expectedSeconds")]
    pub expected_seconds: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EnergySummary {
    pub range: Range,
    #[serde(rename = "totalKWh")]
    pub total_kwh: f64,
    #[serde(rename = "totalDownGB")]
    pub total_down_gb: f64,
    #[serde(rename = "totalUpGB")]
    pub total_up_gb: f64,
    pub coverage: Coverage,
    pub buckets: Vec<EnergyBar>,
}

#[derive(Default, Clone, Copy)]
struct Sums {
    watt_seconds: f64,
    samples: f64,
    downlink_bits: f64,
    uplink_bits: f64,
}

impl Sums {
    fn add(&mut self, bucket: &MinuteBucket) {
        self.watt_seconds += bucket.watt_seconds;
        self.samples += bucket.samples;
        self.downlink_bits += bucket.downlink_bits.unwrap_or(0.0);
        self.uplink_bits += bucket.uplink_bits.unwrap_or(0.0);
    }
    fn kwh(&self) -> f64 {
        self.watt_seconds / 3_600_000.0
    }
}

const BITS_PER_GB: f64 = 8e9;

pub fn summarize_energy(buckets: &[MinuteBucket], range: Range, now_ms: i64) -> EnergySummary {
    let (grouping, bounds) = (range.grouping(), range.bounds(now_ms));
    let mut groups: HashMap<i64, Sums> = HashMap::new();
    let mut total = Sums::default();
    for bucket in buckets {
        let key = grouping.key_of(bucket.minute);
        groups.entry(key).or_default().add(bucket);
        total.add(bucket);
    }
    let bar = |t| {
        let group = groups.get(&t);
        EnergyBar {
            t,
            kwh: group.map(Sums::kwh),
            down_gb: group.map(|sums| sums.downlink_bits / BITS_PER_GB),
            up_gb: group.map(|sums| sums.uplink_bits / BITS_PER_GB),
            sampled_seconds: group.map_or(0.0, |sums| sums.samples),
            expected_seconds: grouping.expected_seconds(t, bounds),
        }
    };
    EnergySummary {
        range,
        total_kwh: total.kwh(),
        total_down_gb: total.downlink_bits / BITS_PER_GB,
        total_up_gb: total.uplink_bits / BITS_PER_GB,
        coverage: Coverage::of(total.samples, bounds),
        buckets: grouping.keys_in(bounds).into_iter().map(bar).collect(),
    }
}
