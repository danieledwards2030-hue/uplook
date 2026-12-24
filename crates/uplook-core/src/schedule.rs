//! Weekly and dated timetables that allow or block a device.

use crate::local_time::{day_start_after, instant_ms, wall, weekday};
use crate::number;
use jiff::ToSpan;
use serde::{Deserialize, Serialize};

const MINUTES_PER_DAY: i64 = 1440;
const DAY_MS: i64 = 86_400_000;
const HORIZON_DAYS: i64 = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleWindow {
    /// Sunday is 0. Empty means every day from `from_date` to `to_date`.
    pub weekdays: Vec<u8>,
    /// Minutes of the local day. An end at or before the start runs past midnight.
    pub start_minute: i64,
    pub end_minute: i64,
    /// Local dates, `YYYY-MM-DD`, both included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_date: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScheduleMode {
    Allow,
    Block,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    pub mode: ScheduleMode,
    pub windows: Vec<ScheduleWindow>,
}

/// A stretch of time over which a schedule gives one answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleSegment {
    pub blocked: bool,
    pub end_ms: i64,
}

fn minute_of_day(day_start_ms: i64, minute: i64) -> i64 {
    let midnight = wall(day_start_ms).start_of_day();
    instant_ms(midnight.saturating_add(minute.minutes()))
}

impl ScheduleWindow {
    fn span_end_minute(&self) -> i64 {
        if self.end_minute > self.start_minute {
            self.end_minute
        } else {
            self.end_minute + MINUTES_PER_DAY
        }
    }

    fn runs_on(&self, day_start_ms: i64) -> bool {
        let day = wall(day_start_ms);
        let dated = self.from_date.is_some() || self.to_date.is_some();
        if dated {
            let key = day.date().to_string();
            if self.from_date.as_ref().is_some_and(|from| key < *from)
                || self.to_date.as_ref().is_some_and(|to| key > *to)
            {
                return false;
            }
        }
        if self.weekdays.is_empty() {
            return dated;
        }
        self.weekdays
            .iter()
            .any(|held| i64::from(*held) == weekday(day))
    }

    /// In a run that began today, or one that began yesterday and passed midnight.
    fn contains(&self, at_ms: i64) -> bool {
        [0, -1].into_iter().any(|offset| {
            let day = day_start_after(at_ms, offset);
            self.runs_on(day)
                && at_ms >= minute_of_day(day, self.start_minute)
                && at_ms < minute_of_day(day, self.span_end_minute())
        })
    }
}

impl Schedule {
    /// Whether it has anything to say at all.
    pub fn active(&self) -> bool {
        !self.windows.is_empty()
    }

    fn inside(&self, at_ms: i64) -> bool {
        self.windows.iter().any(|window| window.contains(at_ms))
    }

    fn day_is_scheduled(&self, at_ms: i64) -> bool {
        let day = day_start_after(at_ms, 0);
        self.windows.iter().any(|window| window.runs_on(day))
    }

    pub fn governs(&self, at_ms: i64) -> bool {
        self.inside(at_ms) || self.day_is_scheduled(at_ms)
    }

    /// An allowing schedule blocks only on the days it names.
    pub fn blocked_at(&self, at_ms: i64) -> bool {
        let inside = self.inside(at_ms);
        match self.mode {
            ScheduleMode::Block => inside,
            ScheduleMode::Allow => !inside && self.day_is_scheduled(at_ms),
        }
    }

    /// Every later moment the answer could change at.
    fn boundaries(&self, at_ms: i64) -> Vec<i64> {
        let mut found = Vec::new();
        for offset in -1..=HORIZON_DAYS {
            let day = day_start_after(at_ms, offset);
            found.push(day);
            for window in self.windows.iter().filter(|window| window.runs_on(day)) {
                found.push(minute_of_day(day, window.start_minute));
                found.push(minute_of_day(day, window.span_end_minute()));
            }
        }
        found.retain(|boundary| *boundary > at_ms);
        found.sort_unstable();
        found.dedup();
        found
    }

    /// The answer now, and when to ask again.
    pub fn segment(&self, at_ms: i64) -> ScheduleSegment {
        let blocked = self.blocked_at(at_ms);
        let change = self
            .boundaries(at_ms)
            .into_iter()
            .find(|boundary| self.blocked_at(*boundary) != blocked);
        ScheduleSegment {
            blocked,
            end_ms: change.unwrap_or(at_ms + DAY_MS),
        }
    }

    /// The one-line form, such as `allow;12345@960-1200`.
    pub fn to_param(&self) -> String {
        let mode = match self.mode {
            ScheduleMode::Allow => "allow",
            ScheduleMode::Block => "block",
        };
        let mut parts = vec![mode.to_owned()];
        for window in &self.windows {
            let mut weekdays = window.weekdays.clone();
            weekdays.sort_unstable();
            let days: String = weekdays.iter().map(u8::to_string).collect();
            let run = if window.from_date.is_none() && window.to_date.is_none() {
                String::new()
            } else {
                let date = |held: &Option<String>| held.clone().unwrap_or_default();
                format!("~{}..{}", date(&window.from_date), date(&window.to_date))
            };
            parts.push(format!(
                "{days}{run}@{}-{}",
                window.start_minute, window.end_minute
            ));
        }
        parts.join(";")
    }

    /// Reads `to_param`'s form. Windows it cannot read are left out, and a schedule
    /// with none left is no schedule.
    pub fn from_param(value: &str) -> Option<Self> {
        let mut parts = value.split(';');
        let mode = match parts.next()? {
            "allow" => ScheduleMode::Allow,
            "block" => ScheduleMode::Block,
            _ => return None,
        };
        let windows: Vec<_> = parts.filter_map(window_from_param).collect();
        (!windows.is_empty()).then_some(Self { mode, windows })
    }
}

fn is_date(text: &str) -> bool {
    text.len() == 10
        && text.bytes().enumerate().all(|(at, byte)| match at {
            4 | 7 => byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

fn minute_from_param(text: Option<&str>) -> Option<i64> {
    let text = text.filter(|text| !text.trim().is_empty())?;
    let minute = number::parse(text);
    minute
        .is_finite()
        .then(|| number::round(minute).clamp(0.0, MINUTES_PER_DAY as f64) as i64)
}

fn window_from_param(value: &str) -> Option<ScheduleWindow> {
    let mut halves = value.split('@');
    let days = halves.next().unwrap_or_default();
    let mut span = halves.next().unwrap_or_default().split('-');
    let start_minute = minute_from_param(span.next())?;
    let end_minute = minute_from_param(span.next())?;

    let mut days = days.split('~');
    let mut weekdays: Vec<u8> = Vec::new();
    for character in days.next().unwrap_or_default().chars() {
        if let Some(day) = character.to_digit(10).filter(|day| *day <= 6)
            && !weekdays.contains(&(day as u8))
        {
            weekdays.push(day as u8);
        }
    }
    let mut run = days.next().unwrap_or_default().split("..");
    let mut date = || run.next().filter(|text| is_date(text)).map(str::to_owned);
    let (from_date, to_date) = (date(), date());
    if weekdays.is_empty() && from_date.is_none() && to_date.is_none() {
        return None;
    }
    Some(ScheduleWindow {
        weekdays,
        start_minute,
        end_minute,
        from_date,
        to_date,
    })
}
