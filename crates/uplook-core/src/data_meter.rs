//! Data limits, time limits and timetables on devices, and when each is reached.

use crate::alert_definitions::AlertSpec;
use crate::local_time::{
    add_months, day_start_after, instant_ms, month_start, settle, wall, weekday,
};
use crate::number::{self, fixed, round};
use crate::schedule::Schedule;
use crate::telemetry::Severity;
use indexmap::IndexMap;
use jiff::ToSpan;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{HashMap, HashSet};

const DAY_MS: f64 = 86_400_000.0;
/// How long a reached limit stays on show as an alert.
pub const METER_ALERT_HOLD_MS: f64 = 60_000.0;
pub const MAX_COUNTDOWN_MS: f64 = 24.0 * 3_600_000.0;
pub const CONNECT_ACCOUNT_ADVICE: &str = "alerts.dataLimit.connectAdvice";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeterReading {
    pub client_key: String,
    pub lifetime_rx: f64,
    pub lifetime_tx: f64,
}

/// How often an allowance starts again. A day of the month past its end means the
/// last day.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum MeterCycle {
    Daily,
    /// Sunday is 0.
    Weekly {
        weekday: f64,
    },
    Monthly {
        day: f64,
    },
    Custom {
        days: f64,
        start_ms: f64,
    },
    Billing {
        day: f64,
    },
    Once,
}

/// JSON has no infinity, so an endless period is stored as null.
fn null_as_endless<'de, D: Deserializer<'de>>(input: D) -> Result<f64, D::Error> {
    Ok(Option::deserialize(input)?.unwrap_or(f64::INFINITY))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeterRule {
    pub client_key: String,
    /// Zero for a rule that limits only time.
    pub allocation_bytes: f64,
    pub auto_pause: bool,
    pub cycle: MeterCycle,
    /// The device's lifetime counters when the period began, and as last seen.
    pub anchor_rx: f64,
    pub anchor_tx: f64,
    pub observed_rx: f64,
    pub observed_tx: f64,
    pub period_start_ms: f64,
    #[serde(deserialize_with = "null_as_endless")]
    pub period_end_ms: f64,
    pub acted_this_cycle: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reached_at_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_ms: Option<f64>,
    pub created_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    /// The group's members draw on one allowance between them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_allowance: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub countdown_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub countdown_start_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub countdown_acted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<Schedule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_end_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_blocked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_acted: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MeterEvent {
    Reached,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeterTransition {
    pub kind: MeterEvent,
    pub client_key: String,
    pub usage_bytes: f64,
    pub at_ms: f64,
    pub rule: MeterRule,
}

// ── Showing amounts ──

pub fn format_allowance(bytes: f64) -> String {
    if bytes >= 1e12 {
        format!("{} TB", fixed(bytes / 1e12, 2))
    } else {
        format!("{} GB", fixed(bytes / 1e9, 1))
    }
}

/// Hours and minutes, to the nearest minute.
pub fn split_duration(total_ms: f64) -> (u64, u64) {
    let whole = round(total_ms / 60_000.0).max(0.0) as u64;
    (whole / 60, whole % 60)
}

pub fn format_duration(total_ms: f64) -> String {
    match split_duration(total_ms) {
        (0, minutes) => format!("{minutes}m"),
        (hours, 0) => format!("{hours}h"),
        (hours, minutes) => format!("{hours}h {minutes}m"),
    }
}

// ── Periods ──

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Period {
    pub start_ms: f64,
    pub end_ms: f64,
}

/// `day` of the month this many months on. Keeps the hour the first of this month
/// began at, as the original does.
fn day_of_month(at_ms: i64, day: f64, months: i64) -> f64 {
    let first = add_months(month_start(at_ms), months);
    let day = day.min(f64::from(first.days_in_month())) as i64;
    instant_ms(settle(first.saturating_add((day - 1).days()))) as f64
}

impl MeterCycle {
    /// Reads a cycle from its request parameters, bringing numbers into range.
    pub fn from_params(read: impl Fn(&str) -> Option<String>, now_ms: f64) -> Option<Self> {
        let number = |name: &str, fallback: f64| {
            let text = read(name).filter(|text| !text.trim().is_empty());
            let value = text.map_or(f64::NAN, |text| number::parse(&text));
            if value.is_finite() { value } else { fallback }
        };
        let day_of_month = || number("day", 1.0).clamp(1.0, 31.0);
        Some(match read("cycle")?.as_str() {
            "daily" => Self::Daily,
            "once" => Self::Once,
            "weekly" => Self::Weekly {
                weekday: number("weekday", 1.0).clamp(0.0, 6.0),
            },
            "monthly" => Self::Monthly {
                day: day_of_month(),
            },
            "billing" => Self::Billing {
                day: day_of_month(),
            },
            "custom" => Self::Custom {
                days: number("days", 30.0).max(1.0),
                start_ms: number("start", now_ms),
            },
            _ => return None,
        })
    }

    /// The period a moment falls in. Days and weeks run between local starts of day,
    /// so they last an hour more or less where the clocks change.
    pub fn period(self, at_ms: f64) -> Period {
        let at = at_ms as i64;
        let days = |back: i64, length: i64| Period {
            start_ms: day_start_after(at, -back) as f64,
            end_ms: day_start_after(at, length - back) as f64,
        };
        match self {
            Self::Daily => days(0, 1),
            Self::Weekly { weekday: first } => {
                let back = (weekday(wall(at)) as f64 - first + 7.0) % 7.0;
                days(back.ceil() as i64, 7)
            }
            Self::Monthly { day } | Self::Billing { day } => {
                let this_month = day_of_month(at, day, 0);
                if at_ms >= this_month {
                    Period {
                        start_ms: this_month,
                        end_ms: day_of_month(at, day, 1),
                    }
                } else {
                    Period {
                        start_ms: day_of_month(at, day, -1),
                        end_ms: this_month,
                    }
                }
            }
            Self::Custom { days, start_ms } => {
                let span = round(days).max(1.0) * DAY_MS;
                let start_ms = start_ms + ((at_ms - start_ms) / span).floor() * span;
                Period {
                    start_ms,
                    end_ms: start_ms + span,
                }
            }
            Self::Once => Period {
                start_ms: 0.0,
                end_ms: f64::INFINITY,
            },
        }
    }

    /// The period as a rule records it: one that never repeats begins now.
    fn period_for_rule(self, now_ms: f64) -> Period {
        let period = self.period(now_ms);
        match self {
            Self::Once => Period {
                start_ms: now_ms,
                ..period
            },
            _ => period,
        }
    }
}

// ── What a rule says ──

/// Bytes used under shared allowances, by group.
pub type SharedUsage = IndexMap<String, f64>;

impl MeterRule {
    /// Brings a rule saved by an older version up to date.
    pub fn restored(mut self) -> Self {
        if self.countdown_ms.is_some() && self.countdown_start_ms.is_none() {
            self.countdown_start_ms = Some(self.period_start_ms);
            self.countdown_acted = Some(self.acted_this_cycle);
        }
        self
    }

    pub fn usage_bytes(&self) -> f64 {
        (self.observed_rx - self.anchor_rx).max(0.0) + (self.observed_tx - self.anchor_tx).max(0.0)
    }

    fn sharing_group(&self) -> Option<&str> {
        let shared = self.shared_allowance == Some(true);
        self.group_id.as_deref().filter(|_| shared)
    }

    /// Whether the whole group reaches this limit at once, and so gets one alert.
    pub fn announces_as_group(&self) -> bool {
        self.group_id.is_some()
            && (self.shared_allowance == Some(true) || self.countdown_ms.is_some())
    }

    pub fn announcement_subject(&self) -> String {
        match &self.group_id {
            Some(group) if self.announces_as_group() => format!("group:{group}"),
            _ => self.client_key.clone(),
        }
    }

    /// What counts against the allowance: the group's use where it is shared.
    pub fn charged_bytes(&self, shared: &SharedUsage) -> f64 {
        self.sharing_group()
            .and_then(|group| shared.get(group).copied())
            .unwrap_or_else(|| self.usage_bytes())
    }

    pub fn allocation_spent(&self, shared: &SharedUsage) -> bool {
        self.allocation_bytes > 0.0 && self.charged_bytes(shared) >= self.allocation_bytes
    }

    pub fn countdown_started_ms(&self) -> f64 {
        self.countdown_start_ms.unwrap_or(self.period_start_ms)
    }

    pub fn countdown_left_ms(&self, now_ms: f64) -> Option<f64> {
        let countdown = self.countdown_ms?;
        Some((self.countdown_started_ms() + countdown - now_ms).max(0.0))
    }

    pub fn countdown_spent(&self, now_ms: f64) -> bool {
        self.countdown_left_ms(now_ms) == Some(0.0)
    }

    /// Whether the timetable is blocking now.
    pub fn window_shut(&self) -> bool {
        self.window_blocked == Some(true)
    }

    pub fn spent(&self, now_ms: f64, shared: &SharedUsage) -> bool {
        self.allocation_spent(shared) || self.countdown_spent(now_ms) || self.window_shut()
    }

    /// Whether the rule wants the device kept offline.
    pub fn holds_device(&self) -> bool {
        self.acted_this_cycle || self.countdown_acted == Some(true) || self.window_shut()
    }

    pub fn key(&self) -> String {
        rule_key(&self.client_key, self.group_id.as_deref())
    }

    fn begin_period(&mut self, now_ms: f64) {
        let period = self.cycle.period_for_rule(now_ms);
        self.anchor_rx = self.observed_rx;
        self.anchor_tx = self.observed_tx;
        self.period_start_ms = period.start_ms;
        self.period_end_ms = period.end_ms;
        self.acted_this_cycle = false;
    }

    fn begin_window(&mut self, now_ms: f64) {
        if let Some(schedule) = self.schedule.as_ref().filter(|held| held.active()) {
            let segment = schedule.segment(now_ms as i64);
            self.window_end_ms = Some(segment.end_ms as f64);
            self.window_blocked = Some(segment.blocked);
            self.window_acted = Some(false);
        }
    }

    fn set_schedule(&mut self, schedule: Option<Schedule>, now_ms: f64) {
        self.schedule = schedule.filter(Schedule::active);
        self.window_end_ms = None;
        self.window_blocked = None;
        self.window_acted = None;
        self.begin_window(now_ms);
    }

    fn set_countdown(&mut self, countdown_ms: Option<f64>, now_ms: f64) {
        self.countdown_ms = countdown_ms;
        self.countdown_start_ms = countdown_ms.map(|_| now_ms);
        self.countdown_acted = countdown_ms.map(|_| false);
    }

    /// Starts the period again now, with nothing used.
    pub fn restart(&mut self, now_ms: f64) {
        self.begin_period(now_ms);
        self.reached_at_ms = None;
        self.set_countdown(self.countdown_ms, now_ms);
        self.begin_window(now_ms);
    }
}

pub fn rule_key(client_key: &str, group_id: Option<&str>) -> String {
    format!("{}:{client_key}", group_id.unwrap_or("device"))
}

pub fn shared_usage_by_group(rules: &[MeterRule]) -> SharedUsage {
    let mut totals = SharedUsage::new();
    for rule in rules {
        if let Some(group) = rule.sharing_group() {
            *totals.entry(group.to_owned()).or_default() += rule.usage_bytes();
        }
    }
    totals
}

// ── Keeping rules up to date ──

/// Brings every rule up to now, and reports the limits reached and the alerts to end.
pub fn evaluate_meters(
    rules: &[MeterRule],
    readings: &[MeterReading],
    now_ms: f64,
) -> (Vec<MeterRule>, Vec<MeterTransition>) {
    let readings: HashMap<&str, &MeterReading> = readings
        .iter()
        .map(|reading| (reading.client_key.as_str(), reading))
        .collect();
    let mut rules = rules.to_vec();
    for rule in &mut rules {
        if let Some(reading) = readings.get(rule.client_key.as_str()) {
            rule.observed_rx = reading.lifetime_rx;
            rule.observed_tx = reading.lifetime_tx;
        }
        if now_ms >= rule.window_end_ms.unwrap_or(0.0) {
            rule.begin_window(now_ms);
        }
        if now_ms >= rule.period_end_ms {
            rule.begin_period(now_ms);
        }
    }

    let shared = shared_usage_by_group(&rules);
    let mut transitions = Vec::new();
    for rule in &mut rules {
        let usage_bytes = rule.charged_bytes(&shared);
        let mut note = |kind, rule: &MeterRule| {
            transitions.push(MeterTransition {
                kind,
                client_key: rule.client_key.clone(),
                usage_bytes,
                at_ms: now_ms,
                rule: rule.clone(),
            });
        };
        // A rule that has already acted on one limit says nothing about the other.
        let mut held = rule.acted_this_cycle || rule.countdown_acted == Some(true);
        if !rule.acted_this_cycle && rule.allocation_spent(&shared) {
            rule.acted_this_cycle = true;
            if !held {
                rule.reached_at_ms = Some(now_ms);
                note(MeterEvent::Reached, rule);
            }
            held = true;
        }
        if rule.countdown_acted != Some(true) && rule.countdown_spent(now_ms) {
            rule.countdown_acted = Some(true);
            if !held {
                rule.reached_at_ms = Some(now_ms);
                note(MeterEvent::Reached, rule);
            }
        }
        if rule.window_shut() {
            rule.window_acted = Some(true);
        }
        if rule
            .reached_at_ms
            .is_some_and(|reached| now_ms - reached >= METER_ALERT_HOLD_MS)
        {
            rule.reached_at_ms = None;
            note(MeterEvent::Expired, rule);
        }
    }
    (rules, transitions)
}

/// Keeps one announcement for a limit its whole group reached.
pub fn collapse_group_announcements(transitions: &[MeterTransition]) -> Vec<&MeterTransition> {
    let mut seen = HashSet::new();
    transitions
        .iter()
        .filter(|transition| {
            let rule = &transition.rule;
            !rule.announces_as_group()
                || seen.insert((rule.announcement_subject(), transition.kind))
        })
        .collect()
}

/// Moves rules to the keys their devices go by now. Where two land on one, the more
/// recently changed is kept.
pub fn resolve_rule_keys(
    rules: Vec<MeterRule>,
    resolve: impl Fn(&str) -> String,
) -> Vec<MeterRule> {
    let mut kept: IndexMap<String, MeterRule> = IndexMap::new();
    for mut rule in rules {
        rule.client_key = resolve(&rule.client_key);
        let updated = |rule: &MeterRule| rule.updated_ms.unwrap_or(0.0);
        let held = kept.get(&rule.key());
        if held.is_none_or(|held| updated(held) < updated(&rule)) {
            kept.insert(rule.key(), rule);
        }
    }
    kept.into_values().collect()
}

/// What someone asked for, and the device's counters as they stand.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeterRuleTerms {
    pub client_key: String,
    pub allocation_bytes: f64,
    #[serde(default)]
    pub auto_pause: Option<bool>,
    pub cycle: MeterCycle,
    pub lifetime_rx: f64,
    pub lifetime_tx: f64,
    pub now_ms: f64,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub shared_allowance: Option<bool>,
    #[serde(default)]
    pub countdown_ms: Option<f64>,
    #[serde(default)]
    pub schedule: Option<Schedule>,
    /// What already counts against the allowance, if not just this device's use.
    #[serde(default)]
    pub charged_bytes: Option<f64>,
}

impl MeterRuleTerms {
    fn countdown(&self) -> Option<f64> {
        self.countdown_ms
            .map(|asked| round(asked).clamp(1.0, MAX_COUNTDOWN_MS))
    }

    fn sharing(&self) -> Option<bool> {
        self.shared_allowance.filter(|shared| *shared)
    }

    pub fn create(&self) -> MeterRule {
        let period = self.cycle.period_for_rule(self.now_ms);
        let mut rule = MeterRule {
            client_key: self.client_key.clone(),
            allocation_bytes: self.allocation_bytes,
            auto_pause: self.auto_pause.unwrap_or(true),
            cycle: self.cycle,
            anchor_rx: self.lifetime_rx,
            anchor_tx: self.lifetime_tx,
            observed_rx: self.lifetime_rx,
            observed_tx: self.lifetime_tx,
            period_start_ms: period.start_ms,
            period_end_ms: period.end_ms,
            acted_this_cycle: false,
            reached_at_ms: None,
            updated_ms: Some(self.now_ms),
            created_ms: self.now_ms,
            group_id: self.group_id.clone(),
            shared_allowance: self.sharing(),
            countdown_ms: None,
            countdown_start_ms: None,
            countdown_acted: None,
            schedule: None,
            window_end_ms: None,
            window_blocked: None,
            window_acted: None,
        };
        rule.set_countdown(self.countdown(), self.now_ms);
        rule.set_schedule(self.schedule.clone(), self.now_ms);
        rule
    }

    /// Changes a rule without losing what has been used. Its period and timetable run
    /// on unless they were changed.
    pub fn update(&self, existing: &MeterRule) -> MeterRule {
        let mut rule = MeterRule {
            allocation_bytes: self.allocation_bytes,
            auto_pause: self.auto_pause.unwrap_or(existing.auto_pause),
            cycle: self.cycle,
            updated_ms: Some(self.now_ms),
            group_id: self.group_id.clone(),
            shared_allowance: self.sharing(),
            ..existing.clone()
        };
        if existing.cycle != self.cycle {
            let period = self.cycle.period_for_rule(self.now_ms);
            rule.period_start_ms = period.start_ms;
            rule.period_end_ms = period.end_ms;
        }
        rule.set_countdown(self.countdown(), self.now_ms);
        if existing.schedule != self.schedule {
            rule.set_schedule(self.schedule.clone(), self.now_ms);
        }
        if rule.announcement_subject() != existing.announcement_subject() {
            rule.reached_at_ms = None;
        }
        // More room than has been used lifts the hold.
        let charged = self.charged_bytes.unwrap_or_else(|| rule.usage_bytes());
        rule.acted_this_cycle &= charged >= rule.allocation_bytes;
        rule
    }

    pub fn upsert(&self, existing: Option<&MeterRule>) -> MeterRule {
        existing.map_or_else(|| self.create(), |existing| self.update(existing))
    }
}

// ── Announcing a limit ──

pub fn data_limit_alert_key(subject: &str) -> String {
    format!("dataLimit:{subject}")
}

pub fn data_limit_alert_spec(
    rule: &MeterRule,
    device_name: &str,
    group_name: Option<&str>,
    advice: Option<&str>,
) -> AlertSpec {
    let (limit, amount) = match rule.countdown_ms {
        Some(countdown) => ("time", ("duration", format_duration(countdown))),
        None => (
            "allowance",
            ("allowance", format_allowance(rule.allocation_bytes)),
        ),
    };
    let group = if rule.announces_as_group() && group_name.is_some() {
        "Group"
    } else {
        ""
    };
    let subject = group_name.unwrap_or(device_name).to_owned();
    let vars = [("subject", subject), amount].map(|(name, value)| (name.to_owned(), value));
    AlertSpec {
        key: data_limit_alert_key(&rule.announcement_subject()).into(),
        ok: format!("alerts.dataLimit.{limit}Ok{group}").into(),
        firing: format!("alerts.dataLimit.{limit}Firing{group}").into(),
        advice: advice.map(|advice| advice.to_owned().into()),
        vars: Some(vars.into()),
        severity: Severity::Warning,
        notify: Some(true),
        notify_clear: Some(false),
    }
}
