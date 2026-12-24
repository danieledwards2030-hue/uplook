//! Local calendar time, read the way JavaScript's `Date` reads it.
//!
//! `DateTime` here is a wall-clock time. `settle` gives the one a clock change turns
//! it into, and must follow every step that moves a date while keeping its hour.

use jiff::{Timestamp, ToSpan, civil::DateTime, tz::TimeZone};

/// Local wall-clock time.
pub fn wall(ms: i64) -> DateTime {
    let at = Timestamp::from_millisecond(ms).unwrap_or_default();
    TimeZone::system().to_datetime(at)
}

/// The instant a wall-clock time names. One that a clock change skips lands as much
/// later as the change skipped, and a repeated one is the first of the two: the
/// same reading JavaScript's `Date` gives.
pub fn instant_ms(wall_time: DateTime) -> i64 {
    let zoned = TimeZone::system()
        .to_ambiguous_zoned_datetime(wall_time)
        .compatible();
    zoned.map_or(0, |at| at.timestamp().as_millisecond())
}

pub fn instant_sec(wall_time: DateTime) -> i64 {
    instant_ms(wall_time).div_euclid(1000)
}

pub fn settle(wall_time: DateTime) -> DateTime {
    wall(instant_ms(wall_time))
}

/// `setHours(0)`, as the wall-clock time it really lands on: 01:00 on a day that
/// has no midnight. Callers that go on to change the date keep that hour, as the
/// original does, because its month keys are in people's saved history.
pub fn day_start(ms: i64) -> DateTime {
    settle(wall(ms).start_of_day())
}

/// The first of the month, at the hour `day_start` landed on.
pub fn month_start(ms: i64) -> DateTime {
    settle(day_start(ms).first_of_month())
}

pub fn add_days(at: DateTime, days: i64) -> DateTime {
    settle(at.saturating_add(days.days()))
}

/// A day the month lacks runs on into the next, so callers start from the first.
pub fn add_months(at: DateTime, months: i64) -> DateTime {
    let first = at.first_of_month().saturating_add(months.months());
    settle(first.saturating_add((i64::from(at.day()) - 1).days()))
}

/// The local start of the day this many days on: midnight, or the first moment
/// after it where a clock change skips midnight.
pub fn day_start_after(ms: i64, days: i64) -> i64 {
    let date = wall(ms).start_of_day().saturating_add(days.days());
    instant_ms(date.start_of_day())
}

/// Sunday is 0.
pub fn weekday(at: DateTime) -> i64 {
    i64::from(at.weekday().to_sunday_zero_offset())
}

pub fn days_since_monday(at: DateTime) -> i64 {
    i64::from(at.weekday().to_monday_zero_offset())
}

/// Months since year 0, for telling one calendar month from another.
pub fn month_number(ms: i64) -> i64 {
    let at = wall(ms);
    i64::from(at.year()) * 12 + i64::from(at.month()) - 1
}
