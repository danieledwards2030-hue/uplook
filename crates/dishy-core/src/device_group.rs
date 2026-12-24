//! Groups of devices under one limit, written out as a rule for each member.

use crate::data_meter::{
    MeterCycle, MeterReading, MeterRule, MeterRuleTerms, rule_key, shared_usage_by_group,
};
use crate::schedule::Schedule;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GroupAllowance {
    /// One allowance between them.
    Pooled,
    PerMember,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceGroup {
    pub group_id: String,
    pub name: String,
    pub member_keys: Vec<String>,
    pub allocation_bytes: f64,
    pub auto_pause: bool,
    pub cycle: MeterCycle,
    pub mode: GroupAllowance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub countdown_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<Schedule>,
    pub updated_ms: f64,
    pub created_ms: f64,
}

impl DeviceGroup {
    fn is_pooled(&self) -> bool {
        self.mode == GroupAllowance::Pooled
    }

    /// Whether a rule already says what this group asks for.
    fn matches(&self, rule: &MeterRule) -> bool {
        rule.shared_allowance.unwrap_or(false) == self.is_pooled()
            && rule.allocation_bytes == self.allocation_bytes
            && rule.auto_pause == self.auto_pause
            && rule.countdown_ms == self.countdown_ms
            && rule.cycle == self.cycle
            && rule.schedule == self.schedule
    }

    /// When the group's countdown began. A new member joins one already running.
    fn clock(&self, rules: &[MeterRule], now_ms: f64) -> Option<f64> {
        self.countdown_ms?;
        let running = rules.iter().find(|rule| {
            rule.group_id.as_ref() == Some(&self.group_id) && rule.countdown_ms == self.countdown_ms
        });
        Some(running.map_or(now_ms, MeterRule::countdown_started_ms))
    }
}

fn base36(mut value: u64) -> String {
    let mut digits = Vec::new();
    loop {
        digits.push(char::from_digit((value % 36) as u32, 36).unwrap_or('0'));
        value /= 36;
        if value == 0 {
            return digits.iter().rev().collect();
        }
    }
}

pub fn new_group_id(taken: &[DeviceGroup], now_ms: u64) -> String {
    loop {
        // Every RandomState is seeded afresh.
        let suffix = RandomState::new().hash_one(now_ms) % 36u64.pow(4);
        let id = format!("group-{}{:0>4}", base36(now_ms), base36(suffix));
        if !taken.iter().any(|group| group.group_id == id) {
            return id;
        }
    }
}

/// A device's groups, last changed first.
pub fn groups_for_device<'a>(groups: &'a [DeviceGroup], client_key: &str) -> Vec<&'a DeviceGroup> {
    let mut found: Vec<_> = groups
        .iter()
        .filter(|group| group.member_keys.iter().any(|key| key == client_key))
        .collect();
    found.sort_by(|a, b| b.updated_ms.total_cmp(&a.updated_ms));
    found
}

/// Moves members to the keys their devices go by now, and drops groups left empty.
pub fn resolve_group_members(
    groups: Vec<DeviceGroup>,
    resolve: impl Fn(&str) -> String,
) -> Vec<DeviceGroup> {
    let resolved = groups.into_iter().map(|mut group| {
        let mut seen = HashSet::new();
        group.member_keys = group.member_keys.iter().map(|key| resolve(key)).collect();
        group.member_keys.retain(|key| seen.insert(key.clone()));
        group
    });
    resolved
        .filter(|group| !group.member_keys.is_empty())
        .collect()
}

/// The rules the groups call for, followed by the rules set on devices themselves.
/// A rule whose terms have not changed is kept as it is, usage and all.
pub fn project_group_rules(
    groups: &[DeviceGroup],
    rules: &[MeterRule],
    counters: &[MeterReading],
    now_ms: f64,
) -> Vec<MeterRule> {
    let rule_by_key: HashMap<String, &MeterRule> =
        rules.iter().map(|rule| (rule.key(), rule)).collect();
    let counter_by_key: HashMap<&str, &MeterReading> = counters
        .iter()
        .map(|reading| (reading.client_key.as_str(), reading))
        .collect();
    let shared = shared_usage_by_group(rules);
    let mut projected = Vec::new();
    let mut claimed = HashSet::new();
    for group in groups {
        let clock = group.clock(rules, now_ms);
        for client_key in &group.member_keys {
            let key = rule_key(client_key, Some(&group.group_id));
            let existing = rule_by_key.get(&key).copied();
            if !claimed.insert(key) {
                continue;
            }
            if let Some(kept) = existing.filter(|rule| group.matches(rule)) {
                projected.push(kept.clone());
                continue;
            }
            let counter = counter_by_key.get(client_key.as_str());
            let observed = existing.map_or((0.0, 0.0), |rule| (rule.observed_rx, rule.observed_tx));
            let (lifetime_rx, lifetime_tx) = counter.map_or(observed, |reading| {
                (reading.lifetime_rx, reading.lifetime_tx)
            });
            let terms = MeterRuleTerms {
                client_key: client_key.clone(),
                allocation_bytes: group.allocation_bytes,
                auto_pause: Some(group.auto_pause),
                cycle: group.cycle,
                lifetime_rx,
                lifetime_tx,
                now_ms,
                group_id: Some(group.group_id.clone()),
                shared_allowance: Some(group.is_pooled()),
                countdown_ms: group.countdown_ms,
                schedule: group.schedule.clone(),
                charged_bytes: Some(existing.map_or(0.0, |rule| rule.charged_bytes(&shared))),
            };
            let mut written = terms.upsert(existing);
            if let Some(clock) = clock {
                written.countdown_start_ms = Some(clock);
                if let Some(rule) = existing.filter(|rule| rule.countdown_started_ms() == clock) {
                    written.countdown_acted = rule.countdown_acted;
                }
            }
            projected.push(written);
        }
    }
    let own = rules.iter().filter(|rule| rule.group_id.is_none());
    projected.extend(own.cloned());
    projected
}
