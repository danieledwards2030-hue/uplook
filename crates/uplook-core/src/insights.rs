//! What the recorded history adds up to: where data use is heading, when the dish
//! drops out, and whether moving it helped.

use crate::alignment::separation_deg;
use crate::energy_buckets::MinuteBucket;
use crate::latency_buckets::{LatencyMinuteBucket, LatencyTotals};
use crate::latency_summary::percentile;
use crate::local_time::wall;
use crate::telemetry::{EventKind, OutageEvent, canonical_cause, outage_event_kind};
use std::collections::HashSet;

const HOUR_S: f64 = 3_600.0;
const DAY_S: f64 = 86_400.0;

// ---- Data use ----

/// Days of recent use that a forecast goes by, and the fewest that say anything.
const PACE_DAYS: usize = 7;
const FEWEST_DAYS: usize = 3;

#[derive(Debug, Clone, PartialEq)]
pub struct Forecast {
    pub total_gb: f64,
    pub per_day_gb: f64,
    /// Counted from the first day of the cycle, when the allowance runs out.
    pub limit_on_day: Option<usize>,
    pub full_days: usize,
}

/// `daily` is each day's use so far, `today` counts from the first day of the cycle, and
/// `days` is how many it has. `None` until enough whole days have gone by.
pub fn forecast(
    daily: &[f64],
    used_gb: f64,
    today: usize,
    days: usize,
    limit_gb: Option<f64>,
) -> Option<Forecast> {
    // Today is not over, so it would drag the pace down.
    let full = daily.len().min(today);
    if full < FEWEST_DAYS || today >= days {
        return None;
    }
    let recent = &daily[full.saturating_sub(PACE_DAYS)..full];
    let per_day_gb = recent.iter().sum::<f64>() / recent.len() as f64;
    let before = (used_gb - daily[full..].iter().sum::<f64>()).max(0.0);
    let after = |days: usize| before + per_day_gb * (days - full) as f64;
    let limit_on_day = limit_gb.filter(|limit| *limit > 0.0).and_then(|limit| {
        if used_gb >= limit {
            return Some(today);
        }
        (today..days).find(|day| after(day + 1) >= limit)
    });
    Some(Forecast {
        total_gb: after(days).max(used_gb),
        per_day_gb,
        limit_on_day,
        full_days: full,
    })
}

// ---- Dropouts ----

/// Whether the link was lost, rather than the dish being off, asleep or busy moving.
pub fn is_dropout(event: &OutageEvent) -> bool {
    outage_event_kind(&event.cause) == EventKind::Outage
        && !matches!(
            canonical_cause(&event.cause).as_str(),
            "SLEEPING" | "BOOTING" | "STOWED" | "CABLE_TEST" | "INHIBIT_RF" | "ACTUATOR_ACTIVITY"
        )
}

fn is_obstructed(event: &OutageEvent) -> bool {
    canonical_cause(&event.cause) == "OBSTRUCTED"
}

fn minute_of(at_ms: f64) -> i64 {
    (at_ms / 60_000.0).floor() as i64 * 60
}

/// Fewest dropouts, and hours of the day recorded, before a pattern is claimed.
const PATTERN_DROPOUTS: usize = 10;
const PATTERN_HOURS: usize = 20;
/// How many times its even share a stretch of the day needs.
const PATTERN_LEAN: f64 = 2.0;
pub const PATTERN_SPAN: usize = 3;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DropoutPattern {
    pub dropouts: usize,
    pub obstructed: usize,
    pub recorded_days: f64,
    /// Dropouts on an average day in each local hour. `None` where little was recorded.
    pub obstructed_by_hour: Vec<Option<f64>>,
    pub other_by_hour: Vec<Option<f64>>,
    /// The first hour of the worst stretch, and its share of all dropouts.
    pub worst: Option<(usize, f64)>,
    pub enough: bool,
}

/// Only dropouts in recorded minutes count, so that gaps in recording do not look calm.
pub fn dropout_pattern(minutes: &[MinuteBucket], events: &[OutageEvent]) -> DropoutPattern {
    let hour_of = |sec: i64| wall(sec * 1000).time().hour() as usize;
    let mut recorded = [0.0; 24];
    let mut kept = HashSet::new();
    for minute in minutes.iter().filter(|minute| minute.samples > 0.0) {
        recorded[hour_of(minute.minute)] += minute.samples;
        kept.insert(minute.minute);
    }
    let (mut blocked, mut other) = ([0.0; 24], [0.0; 24]);
    let mut pattern = DropoutPattern::default();
    for event in events.iter().filter(|event| is_dropout(event)) {
        let minute = minute_of(event.start_ms);
        if !kept.contains(&minute) {
            continue;
        }
        pattern.dropouts += 1;
        if is_obstructed(event) {
            pattern.obstructed += 1;
            blocked[hour_of(minute)] += 1.0;
        } else {
            other[hour_of(minute)] += 1.0;
        }
    }
    let rate = |counts: &[f64; 24]| -> Vec<Option<f64>> {
        (0..24)
            .map(|h| (recorded[h] >= HOUR_S).then(|| counts[h] / (recorded[h] / HOUR_S)))
            .collect()
    };
    pattern.recorded_days = recorded.iter().sum::<f64>() / DAY_S;
    pattern.obstructed_by_hour = rate(&blocked);
    pattern.other_by_hour = rate(&other);
    let each: Vec<Option<f64>> = pattern
        .obstructed_by_hour
        .iter()
        .zip(&pattern.other_by_hour)
        .map(|(a, b)| Some((*a)? + (*b)?))
        .collect();
    pattern.enough = pattern.dropouts >= PATTERN_DROPOUTS
        && each.iter().flatten().count() >= PATTERN_HOURS
        && pattern.recorded_days >= 3.0;
    let total: f64 = each.iter().flatten().sum();
    if pattern.enough && total > 0.0 {
        let share = |from: usize| {
            let span = (from..from + PATTERN_SPAN).filter_map(|h| each[h % 24]);
            span.sum::<f64>() / total
        };
        let worst = (0..24).max_by(|a, b| share(*a).total_cmp(&share(*b)));
        pattern.worst = worst
            .map(|from| (from, share(from)))
            .filter(|(_, share)| *share >= PATTERN_LEAN * PATTERN_SPAN as f64 / 24.0);
    }
    pattern
}

// ---- Moving the dish ----

/// Smaller changes than this are the dish's own uncertainty, or a pole in the wind.
pub const MOVED_DEG: f64 = 3.0;
/// A position held for less was on the way to another.
const STAY_MS: f64 = 30.0 * 60_000.0;

/// Where the dish pointed, from when that was first seen until it was last seen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aim {
    pub at_ms: f64,
    pub seen_ms: f64,
    pub azimuth_deg: f64,
    pub elevation_deg: f64,
}

impl Aim {
    pub fn apart_deg(&self, other: &Self) -> f64 {
        separation_deg(
            self.azimuth_deg,
            self.elevation_deg,
            other.azimuth_deg,
            other.elevation_deg,
        )
    }
}

/// The dish was moved some time between the two moments.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Move {
    pub from_ms: f64,
    pub to_ms: f64,
    /// `None` when the user said when it was.
    pub aims: Option<(Aim, Aim)>,
}

/// The positions the dish was left in, oldest first.
pub fn moves(aims: &[Aim]) -> Vec<Move> {
    let mut stays: Vec<Aim> = Vec::new();
    for (at, aim) in aims.iter().enumerate() {
        let left_ms = aims.get(at + 1).map(|next| next.at_ms);
        if left_ms.is_some_and(|left| left - aim.at_ms < STAY_MS) {
            continue;
        }
        match stays.last_mut() {
            // Back where it was.
            Some(last) if last.apart_deg(aim) < MOVED_DEG => last.seen_ms = aim.seen_ms,
            _ => stays.push(*aim),
        }
    }
    stays
        .windows(2)
        .map(|pair| Move {
            from_ms: pair[0].seen_ms,
            to_ms: pair[1].at_ms,
            aims: Some((pair[0], pair[1])),
        })
        .collect()
}

/// How the link did over a stretch of time, going by what was recorded of it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Spell {
    pub recorded_hours: f64,
    pub dropouts: usize,
    pub dropouts_per_day: f64,
    pub lost_s_per_day: f64,
    pub obstructed_per_day: f64,
    pub latency_ms: Option<f64>,
    pub ping_loss_pct: Option<f64>,
}

/// The most seconds a one-minute row can hold.
const MINUTE_SAMPLES: f64 = 60.0;

/// Old history is kept as one row an hour, with more in it than a minute can hold. A
/// dropout anywhere in that hour counts.
pub fn spell(
    energy: &[MinuteBucket],
    latency: &[LatencyMinuteBucket],
    events: &[OutageEvent],
) -> Spell {
    let mut kept = HashSet::new();
    let mut kept_hours = HashSet::new();
    for row in energy.iter().filter(|row| row.samples > 0.0) {
        kept.insert(row.minute);
        if row.samples > MINUTE_SAMPLES {
            kept_hours.insert(row.minute.div_euclid(3_600));
        }
    }
    let is_kept =
        |minute: i64| kept.contains(&minute) || kept_hours.contains(&minute.div_euclid(3_600));
    let recorded_s: f64 = energy.iter().map(|minute| minute.samples).sum();
    let mut totals = LatencyTotals::default();
    for minute in latency {
        totals.add(&minute.totals);
    }
    let dropouts: Vec<_> = events
        .iter()
        .filter(|event| is_dropout(event) && is_kept(minute_of(event.start_ms)))
        .collect();
    let per_day = |amount: f64| {
        if recorded_s > 0.0 {
            amount * DAY_S / recorded_s
        } else {
            0.0
        }
    };
    let lost_s = dropouts.iter().map(|event| event.duration_ms).sum::<f64>() / 1000.0;
    let obstructed = dropouts.iter().filter(|event| is_obstructed(event)).count();
    Spell {
        recorded_hours: recorded_s / HOUR_S,
        dropouts: dropouts.len(),
        dropouts_per_day: per_day(dropouts.len() as f64),
        lost_s_per_day: per_day(lost_s),
        obstructed_per_day: per_day(obstructed as f64),
        latency_ms: percentile(&totals.dish.bins, 0.5),
        ping_loss_pct: (totals.drop_count > 0.0)
            .then_some(totals.drop_sum / totals.drop_count * 100.0),
    }
}

/// Hours needed on each side of a move before it is judged.
pub const JUDGED_AFTER_H: f64 = 24.0;
const JUDGED_DROPOUTS: usize = 5;
const WORTH_SAYING: f64 = 0.2;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Verdict {
    /// Hours still to record since the move.
    TooEarly(f64),
    /// Too little was recorded before it, which no waiting mends.
    NothingBefore,
    /// Hardly any dropouts either way.
    Calm,
    Same,
    /// How much fewer or more, as a fraction of before.
    Fewer(f64),
    /// `None` when there were none before.
    More(Option<f64>),
}

pub fn verdict(before: &Spell, after: &Spell) -> Verdict {
    if before.recorded_hours < JUDGED_AFTER_H {
        return Verdict::NothingBefore;
    }
    if after.recorded_hours < JUDGED_AFTER_H {
        return Verdict::TooEarly(JUDGED_AFTER_H - after.recorded_hours);
    }
    if before.dropouts + after.dropouts < JUDGED_DROPOUTS {
        return Verdict::Calm;
    }
    if before.dropouts == 0 {
        return Verdict::More(None);
    }
    let change = after.dropouts_per_day / before.dropouts_per_day - 1.0;
    if change <= -WORTH_SAYING {
        Verdict::Fewer(-change)
    } else if change >= WORTH_SAYING {
        Verdict::More(Some(change))
    } else {
        Verdict::Same
    }
}
