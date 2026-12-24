//! The ops that are pure functions of their arguments.

use crate::wire::{self, from_date, from_map, map, plain, undefined};
use crate::{Answer, Args, Failure, failed, out};
use serde::Deserialize;
use serde_json::{Value, json};
use uplook_core::alert_definitions::{AlertSpec, resolve_alerts, sort_by_severity};
use uplook_core::alert_engine::{AlertEngine, NotificationState, NotificationThrottle};
use uplook_core::client_rates::{self as rates, ByteCounters, ThroughputTracker};
use uplook_core::client_totals::{ClientTotals, Observation, Snapshot};
use uplook_core::data_meter::{self as meter, MeterCycle, MeterRule, MeterRuleTerms, SharedUsage};
use uplook_core::energy_summary::{Grouping, Range, summarize_energy};
use uplook_core::host_identity as host;
use uplook_core::latency_buckets as latency;
use uplook_core::latency_summary::{self as grades, Grade, GradeColor};
use uplook_core::postmortem::{self, OutageSource};
use uplook_core::router_presence::{self as presence, RouterPresence};
use uplook_core::schedule::Schedule;
use uplook_core::{
    alert_definitions::AlertSource, device_group, device_pause as pause, ip_address as ip,
    localized, router_config, router_networks as networks, uptime_summary as uptime,
};

impl Args {
    fn number(&self, at: usize) -> Result<f64, Failure> {
        match self.value(at) {
            Value::String(name) => name.parse().map_err(failed),
            other => other.as_f64().ok_or_else(|| failed("not a number")),
        }
    }
    fn now(&self, at: usize) -> Result<i64, Failure> {
        from_date(self.0.get(at)).ok_or_else(|| failed("not a time"))
    }
    fn maybe_text(&self, at: usize) -> Option<String> {
        self.value(at).as_str().map(str::to_owned)
    }
    fn list(&self, at: usize) -> Vec<Value> {
        self.value(at).as_array().cloned().unwrap_or_default()
    }
    fn grouping(&self, at: usize) -> Result<Grouping, Failure> {
        let spec = self.value(at);
        Ok(match spec["group"].as_str() {
            Some("fixed") => Grouping::Fixed(
                spec["fixedSec"]
                    .as_i64()
                    .ok_or_else(|| failed("no length"))?,
            ),
            Some("calendarDay") => Grouping::CalendarDay,
            Some("calendarWeek") => Grouping::CalendarWeek,
            Some("calendarMonth") => Grouping::CalendarMonth,
            _ => return Err(failed("no such grouping")),
        })
    }
    fn shared(&self, at: usize) -> Result<SharedUsage, Failure> {
        let pairs: Vec<(String, f64)> =
            serde_json::from_value(from_map(&self.0[at])).map_err(failed)?;
        Ok(pairs.into_iter().collect())
    }
    fn pauses(&self, at: usize) -> Result<pause::DevicePauses, Failure> {
        let pairs: Vec<(String, pause::DevicePause)> =
            serde_json::from_value(plain(from_map(&self.0[at]))).map_err(failed)?;
        Ok(pairs.into_iter().collect())
    }
}

/// A `new` and `calls` script run against one object.
fn script(
    args: &Args,
    mut call: impl FnMut(&str, &Args) -> Result<Value, Failure>,
) -> Result<Value, Failure> {
    let calls = args.0[0]["calls"].as_array().cloned().unwrap_or_default();
    let replies = calls.iter().map(|entry| {
        let input = Args(entry[1].as_array().cloned().unwrap_or_default());
        call(entry[0].as_str().unwrap_or_default(), &input)
    });
    replies.collect::<Result<Vec<_>, _>>().map(Value::Array)
}

fn made_with(args: &Args) -> Args {
    Args(args.0[0]["new"].as_array().cloned().unwrap_or_default())
}

fn optional(value: Option<impl serde::Serialize>) -> Answer {
    value.map_or(Ok(undefined()), out)
}

fn pauses_out(pauses: &pause::DevicePauses) -> Answer {
    let pairs: Vec<Value> = pauses.iter().map(|pair| json!(pair)).collect();
    Ok(json!({ "$": "map", "v": pairs }))
}

fn rules_out(value: impl serde::Serialize) -> Answer {
    Ok(wire::endless(out(value)?, "periodEndMs"))
}

/// `a=1&b=2` as a request carries it; the first of a repeated name counts.
fn query(text: &str, name: &str) -> Option<String> {
    text.split('&').find_map(|part| {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        (key == name).then(|| {
            let mut bytes = Vec::new();
            let raw = value.as_bytes();
            let mut at = 0;
            while at < raw.len() {
                let hex = value.get(at + 1..at + 3);
                match (
                    raw[at],
                    hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()),
                ) {
                    (b'%', Some(byte)) => {
                        bytes.push(byte);
                        at += 3;
                        continue;
                    }
                    (b'+', _) => bytes.push(b' '),
                    (byte, _) => bytes.push(byte),
                }
                at += 1;
            }
            String::from_utf8_lossy(&bytes).into_owned()
        })
    })
}

fn client_totals(args: &Args) -> Answer {
    let made = made_with(args);
    let mut held = match made.0.is_empty() {
        true => ClientTotals::default(),
        false => ClientTotals::new(made.number(0)?),
    };
    script(args, |method, input| {
        let id = |at| input.value(at).as_u64();
        match method {
            "loadSnapshot" => {
                held.load(input.get::<Snapshot>(0)?);
                Ok(undefined())
            }
            "toSnapshot" => out(held.snapshot()),
            "correctedCounters" => optional(held.corrected_counters(id(0), &input.text(1)?)),
            "hasMac" => out(held.has_mac(&input.text(0)?)),
            "seed" => {
                let counters = ByteCounters {
                    rx_bytes: input.number(1)?,
                    tx_bytes: input.number(2)?,
                };
                let name = input.maybe_text(4);
                out(held.seed(&input.text(0)?, counters, input.number(3)?, name.as_deref()))
            }
            "resolveLegacyMac" => optional(held.resolve_legacy_mac(&input.text(0)?)),
            "notePoll" => {
                let entries = input.list(0);
                let entries = entries.iter().map(|entry| {
                    let mac = entry["macAddress"].as_str().unwrap_or_default();
                    (entry["clientId"].as_u64(), mac)
                });
                out(held.note_poll(entries))
            }
            "observe" => {
                let (mac, name) = (input.text(1)?, input.maybe_text(5));
                let (captive, address) = (input.maybe_text(7), input.maybe_text(9));
                let own = input.value(8);
                let own = own["receivedBytes"].as_f64().zip(own["sentBytes"].as_f64());
                let seen = Observation {
                    client_id: id(0),
                    mac_address: &mac,
                    counters: ByteCounters {
                        rx_bytes: input.number(2)?,
                        tx_bytes: input.number(3)?,
                    },
                    at_ms: input.number(4)?,
                    name: name.as_deref(),
                    captive_client_id: captive.as_deref(),
                    self_traffic: own,
                    ip_address: address.as_deref(),
                };
                let live = input.get::<Vec<String>>(6)?.into_iter().collect();
                held.observe(&seen, &live);
                Ok(undefined())
            }
            "reset" => out(held.reset(&input.text(0)?, input.number(1)?)),
            "remove" => out(held.remove(&input.text(0)?)),
            "clear" => {
                held.clear();
                Ok(undefined())
            }
            "resolveKey" => out(held.resolve_key(&input.text(0)?)),
            "merge" => out(held.merge(&input.text(0)?, &input.text(1)?)),
            "mergeCandidates" => {
                out(held.merge_candidates(input.number(0)?, input.value(1).as_f64()))
            }
            "rejectMerge" => out(held.reject_merge(&input.text(0)?, &input.text(1)?)),
            "compact" => out(held.compact(input.number(0)?)),
            "lifetimes" => out(held.lifetimes()),
            "resolvedAliases" => out(held.resolved_aliases()),
            "totals" => match input.maybe_text(0).filter(|key| !key.is_empty()) {
                Some(key) => out(Vec::from_iter(held.total(&key))),
                None => out(held.totals()),
            },
            _ => Err(Failure::Unsupported),
        }
    })
}

fn on_rule(name: &str, args: &Args) -> Answer {
    let rule: MeterRule = args.get(0)?;
    match name {
        "restoredRule" => rules_out(rule.restored()),
        "usageBytes" => out(rule.usage_bytes()),
        "announcesAsGroup" => out(rule.announces_as_group()),
        "announcementSubject" => out(rule.announcement_subject()),
        "countdownStartMs" => out(rule.countdown_started_ms()),
        "windowShut" => out(rule.window_shut()),
        "ruleHoldsDevice" => out(rule.holds_device()),
        "ruleKey" => out(rule.key()),
        "countdownLeftMs" => out(rule.countdown_left_ms(args.number(1)?)),
        "countdownSpent" => out(rule.countdown_spent(args.number(1)?)),
        "chargedBytes" => out(rule.charged_bytes(&args.shared(1)?)),
        "allocationSpent" => out(rule.allocation_spent(&args.shared(1)?)),
        "ruleSpent" => out(rule.spent(args.number(1)?, &args.shared(2)?)),
        "restartCycle" => {
            let mut rule = rule;
            rule.restart(args.number(1)?);
            rules_out(rule)
        }
        _ => Err(Failure::Unsupported),
    }
}

fn data_meter(name: &str, args: &Args) -> Answer {
    match name {
        "listChanged" => out(args.list(0) != args.list(1)),
        "formatAllowance" => out(meter::format_allowance(args.number(0)?)),
        "splitDuration" => {
            let (hours, minutes) = meter::split_duration(args.number(0)?);
            Ok(json!({ "hours": hours, "minutes": minutes }))
        }
        "formatDuration" => out(meter::format_duration(args.number(0)?)),
        "cycleFromParams" => {
            let text = args.text(0)?;
            out(MeterCycle::from_params(
                |name| query(&text, name),
                args.number(1)?,
            ))
        }
        "periodBounds" => {
            let period = args.get::<MeterCycle>(0)?.period(args.number(1)?);
            Ok(json!({
                "startMs": wire::number(period.start_ms),
                "endMs": wire::number(period.end_ms),
            }))
        }
        "sharedUsageByGroup" => {
            let totals = meter::shared_usage_by_group(&args.get::<Vec<_>>(0)?);
            let pairs: Vec<Value> = totals.iter().map(|pair| json!(pair)).collect();
            Ok(json!({ "$": "map", "v": pairs }))
        }
        "evaluateMeters" => {
            let (rules, transitions) = meter::evaluate_meters(
                &args.get::<Vec<_>>(0)?,
                &args.get::<Vec<_>>(1)?,
                args.number(2)?,
            );
            rules_out(json!({ "rules": rules, "transitions": transitions }))
        }
        "collapseGroupAnnouncements" => {
            rules_out(meter::collapse_group_announcements(&args.get::<Vec<_>>(0)?))
        }
        "createRule" => rules_out(args.get::<MeterRuleTerms>(0)?.create()),
        "upsertRule" => {
            let existing: Option<MeterRule> = args.get(0)?;
            rules_out(args.get::<MeterRuleTerms>(1)?.upsert(existing.as_ref()))
        }
        _ => on_rule(name, args),
    }
}

fn device_pause(name: &str, args: &Args) -> Answer {
    let rules = |at| args.get::<Vec<MeterRule>>(at);
    let blocked = || -> Result<_, Failure> {
        let pairs: Vec<(String, bool)> =
            serde_json::from_value(from_map(&args.0[1])).map_err(failed)?;
        Ok(pairs.into_iter().collect())
    };
    match name {
        "deviceHeld" => out(pause::device_held(&rules(0)?, &args.text(1)?)),
        "devicesOwedPause" => out(pause::devices_owed_pause(&rules(0)?)),
        "pausesOwed" | "releasesOwed" => {
            let decide = match name {
                "pausesOwed" => pause::pauses_owed,
                _ => pause::releases_owed,
            };
            out(decide(
                &rules(0)?,
                &args.pauses(1)?,
                args.number(2)?,
                args.number(3)?,
            ))
        }
        "clearSettledOverrides" => {
            let mut pauses = args.pauses(0)?;
            pause::clear_settled_overrides(&mut pauses, &rules(1)?);
            pauses_out(&pauses)
        }
        "blocksLanded" => out(pause::blocks_landed(&args.pauses(0)?, &blocked()?)),
        "releasedByHand" => out(pause::released_by_hand(&args.pauses(0)?, &blocked()?)),
        "forgetSettled" => {
            let mut pauses = args.pauses(0)?;
            pause::forget_settled(&mut pauses, &rules(1)?);
            pauses_out(&pauses)
        }
        "notePause" => {
            let mut pauses = args.pauses(0)?;
            let mut next = args.value(2);
            next["clientKey"] = args.value(1);
            pause::note_pause(&mut pauses, serde_json::from_value(next).map_err(failed)?);
            pauses_out(&pauses)
        }
        _ => Err(Failure::Unsupported),
    }
}

fn schedule(name: &str, args: &Args) -> Answer {
    if name == "scheduleActive" {
        let held: Option<Schedule> = args.get(0)?;
        return out(held.is_some_and(|held| held.active()));
    }
    if name == "parseScheduleParam" {
        let text = args.maybe_text(0);
        return out(text.and_then(|text| Schedule::from_param(&text)));
    }
    let held: Schedule = args.get(0)?;
    match name {
        "formatScheduleParam" => out(held.to_param()),
        "scheduleGoverns" => out(held.governs(args.now(1)?)),
        "blockedAt" => out(held.blocked_at(args.now(1)?)),
        "scheduleSegment" => out(held.segment(args.now(1)?)),
        _ => Err(Failure::Unsupported),
    }
}

fn router_networks(name: &str, args: &Args) -> Answer {
    match name {
        "isSubnetPreset" => out(networks::is_subnet_preset(&args.text(0)?)),
        "routerAddressForSubnet" => out(networks::router_address_for_subnet(&args.text(0)?)),
        "ssidRefusal" => out(networks::ssid_refusal(&args.text(0)?)),
        "splitSsidRefusal" => out(networks::split_ssid_refusal(
            &args.text(0)?,
            args.maybe_text(1).as_deref(),
        )),
        "newPasswordRefusal" => out(networks::new_password_refusal(&args.text(0)?)),
        "currentPasswordRefusal" => out(networks::current_password_refusal(&args.text(0)?)),
        "summarizeNetworks" => out(networks::summarize_networks(&args.list(0))),
        "modeChangeAllowed" => out(networks::mode_change_allowed(
            &args.list(0),
            args.maybe_text(1).as_deref(),
        )),
        "subnetsAvailableTo" => out(networks::subnets_available_to(
            &args.list(0),
            args.maybe_text(1).as_deref(),
        )),
        "passwordsNeeded" => {
            let (held, change) = (args.list(0), args.value(1));
            let changing = change["domain"]
                .as_str()
                .filter(|_| change["action"] != "add");
            let needed = networks::passwords_needed(&held, changing).into_iter();
            out(needed
                .map(|(domain, ssid)| json!({ "domain": domain, "ssid": ssid }))
                .collect::<Vec<_>>())
        }
        "networksUpdateRefusal" => out(networks::networks_update_refusal(&args.value(0))),
        "buildNetworksWrite" => {
            out(networks::build_networks_write(&args.list(0), &args.value(1)).map_err(failed)?)
        }
        "networkChangeVisible" => out(networks::network_change_visible(
            &args.get(0)?,
            &args.list(1),
        )),
        _ => Err(Failure::Unsupported),
    }
}

fn postmortem(name: &str, args: &Args) -> Answer {
    match name {
        "isOutageSourceKey" => out(OutageSource::from_alert_key(&args.text(0)?).is_some()),
        "initialReportHistorySinceMs" => out(postmortem::initial_history_since_ms(
            args.number(0)?,
            args.get(1)?,
        )),
        "reportWindowMs" => out(postmortem::report_window_ms(args.maybe_text(0).as_deref())),
        "foldDishCheck" => out(postmortem::fold_dish_check(
            args.get(0)?,
            args.get(1)?,
            args.number(2)?,
            args.number(3)?,
        )),
        "outageStartMs" => out(postmortem::outage_start_ms(
            args.get(0)?,
            args.number(1)?,
            &args.get::<Vec<_>>(2)?,
        )),
        "buildOutageReport" => out(postmortem::build_outage_report(&args.get(0)?)),
        "assignReports" => {
            let (reports, events) = (args.get::<Vec<_>>(0)?, args.get::<Vec<_>>(1)?);
            let made = postmortem::assign_reports(&reports, &events);
            let pairs: Vec<Value> = made
                .by_event
                .iter()
                .map(|&(event, report)| json!([events[event], reports[report]]))
                .collect();
            let unclaimed: Vec<_> = made.unclaimed.iter().map(|at| &reports[*at]).collect();
            Ok(json!({ "byEvent": { "$": "map", "v": pairs }, "unclaimed": unclaimed }))
        }
        _ => Err(Failure::Unsupported),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Projection {
    groups: Vec<device_group::DeviceGroup>,
    rules: Vec<MeterRule>,
    counters: Vec<meter::MeterReading>,
    now_ms: f64,
}

pub fn answer(op: &str, args: &Args) -> Answer {
    let (module, name) = op.split_once('.').ok_or(Failure::Unsupported)?;
    // A rule's endless period is null in stored JSON, which is what Rust reads.
    let stored;
    let args = match module {
        // A reading that is no number is stored as null.
        "latencyBuckets" if name.starts_with("fold") => {
            stored = Args(
                args.0
                    .iter()
                    .cloned()
                    .map(wire::unreadable_as_null)
                    .collect(),
            );
            &stored
        }
        "dataMeter" | "dataMeterAlert" | "devicePause" | "deviceGroup" => {
            stored = Args(
                args.0
                    .iter()
                    .cloned()
                    .map(wire::unreadable_as_null)
                    .collect(),
            );
            &stored
        }
        _ => args,
    };
    match module {
        "dataMeter" => return data_meter(name, args),
        "devicePause" => return device_pause(name, args),
        "schedule" => return schedule(name, args),
        "routerNetworks" => return router_networks(name, args),
        "postmortem" => return postmortem(name, args),
        _ => {}
    }
    let env = |name: &str| args.value(0)[name].as_str().map(str::to_owned);
    let addresses = |at| args.get::<Vec<String>>(at);
    match op {
        "energySummary.groupKeyOf" => out(args.grouping(1)?.key_of(args.get(0)?)),
        "energySummary.nextGroupKey" => out(args.grouping(1)?.next_key(args.get(0)?)),
        "energySummary.groupKeysInRange" => {
            let bounds = uplook_core::energy_summary::RangeBounds {
                start_sec: args.get(0)?,
                end_sec: args.get(1)?,
            };
            out(args.grouping(2)?.keys_in(bounds))
        }
        "energySummary.energyRangeBounds" => out(args.get::<Range>(0)?.bounds(args.now(1)?)),
        "energySummary.summarizeEnergy" => out(summarize_energy(
            &args.get::<Vec<_>>(0)?,
            args.get(1)?,
            args.now(2)?,
        )),

        "latencyBuckets.binIndexFor" => out(latency::bin_index_for(args.number(0)?)),
        "latencyBuckets.foldSamplesToLatencyMinutes" => Ok(map(
            latency::fold_samples_to_minutes(&args.get::<Vec<_>>(0)?),
            |bucket| bucket.minute,
        )),
        "latencyBuckets.foldLatencyMinutesToMonths" => Ok(map(
            latency::fold_minutes_to_months(&args.get::<Vec<_>>(0)?),
            |bucket| bucket.month,
        )),
        // A copy, which is all it is where values are values.
        "latencyBuckets.replaceLatencyMinuteBucket" => {
            out(args.get::<latency::LatencyMinuteBucket>(1)?)
        }
        "latencyBuckets.addLatencyMonthBucket" => {
            let delta: latency::LatencyMonthBucket = args.get(1)?;
            let Some(mut sum) = args.get::<Option<latency::LatencyMonthBucket>>(0)? else {
                return out(delta);
            };
            sum.totals.add(&delta.totals);
            out(sum)
        }
        "latencyBuckets.latencyMonthKeyOf" => out(latency::month_key(args.get(0)?)),
        "latencyBuckets.latencyYearStartSec" => out(latency::year_start_sec(args.now(0)?)),

        "latencySummary.percentile" => {
            out(grades::percentile(&args.get::<Vec<_>>(0)?, args.number(1)?))
        }
        "latencySummary.qualityScore" => out(grades::quality_score(&args.get(0)?)),
        "latencySummary.gradeFor" => out(Grade::for_score(args.number(0)?)),
        "latencySummary.gradeColorVar" => {
            // The original takes any text, and a grade there is not one of ours is bad.
            let color = args.get::<Grade>(0).map(Grade::color);
            out(match color.unwrap_or(GradeColor::Critical) {
                GradeColor::Good => "--status-good",
                GradeColor::Warm => "--chart-warm",
                GradeColor::Critical => "--status-critical",
            })
        }
        "latencySummary.summarizeLatency" => out(grades::summarize_latency(
            &args.get::<Vec<_>>(0)?,
            args.get(1)?,
            args.now(2)?,
        )),

        "uptimeSummary.isOutage" => out(uptime::is_outage(&args.get(0)?)),
        "uptimeSummary.buildUptimeSummary" => out(uptime::build_uptime_summary(
            &args.get::<Vec<_>>(0)?,
            &args.get::<Vec<_>>(1)?,
            args.number(2)?,
        )),
        "uptimeSummary.dayNoonMs" => {
            let start = args.value(0)["startMs"].as_f64();
            out(uptime::day_noon_ms(start.ok_or_else(|| failed("no day"))?))
        }
        "uptimeSummary.reportsOnDay" => {
            let day = args.value(1);
            let at = |name: &str| day[name].as_f64().ok_or_else(|| failed("no day"));
            let reports: Vec<_> = args.get(0)?;
            out(uptime::reports_on_day(
                &reports,
                at("startMs")?,
                at("endMs")?,
            ))
        }

        "dataMeterAlert.dataLimitAlertKey" => out(meter::data_limit_alert_key(&args.text(0)?)),
        "dataMeterAlert.dataLimitAlertSpec" => {
            let options = args.value(2);
            out(meter::data_limit_alert_spec(
                &args.get(0)?,
                &args.text(1)?,
                options["groupName"].as_str(),
                options["advice"].as_str(),
            ))
        }
        "deviceGroup.groupsForDevice" => out(device_group::groups_for_device(
            &args.get::<Vec<_>>(0)?,
            &args.text(1)?,
        )),
        "deviceGroup.projectGroupRules" => {
            let asked: Projection = args.get(0)?;
            rules_out(device_group::project_group_rules(
                &asked.groups,
                &asked.rules,
                &asked.counters,
                asked.now_ms,
            ))
        }

        "clientTotals.migrateSnapshot" => out(Snapshot::migrate(args.value(0)).map_err(failed)?),
        "clientTotals.ClientTotalsCore" => client_totals(args),
        "throughputTracker.ThroughputTracker" => {
            let mut held = ThroughputTracker::default();
            script(args, |method, input| match method {
                "rates" => out(held.rates(
                    &input.text(0)?,
                    input.get(1)?,
                    input.number(2)?,
                    input.get(3)?,
                )),
                "retain" => {
                    held.retain(&input.get(0)?);
                    Ok(undefined())
                }
                _ => Err(Failure::Unsupported),
            })
        }
        "clientUsage.usageKey" => out(rates::usage_key(
            args.value(0).as_u64(),
            args.maybe_text(1).as_deref(),
        )),
        "clientHistory.foldMinuteCollisions" => {
            out(rates::fold_minute_collisions(&args.get::<Vec<_>>(0)?))
        }
        "dishClient.throughputMbps" => out(rates::throughput_mbps(&args.value(0))),
        "dishClient.clientHasCounters" => out(rates::client_has_counters(&args.value(0))),

        "ipAddress.expandIpv6" => out(ip::expand_ipv6(&args.text(0)?)),
        "ipAddress.normalizeIpAddress" => out(ip::normalize_ip_address(&args.text(0)?)),
        "ipAddress.originFor" => out(ip::origin_for(&args.text(0)?, args.get(1)?)),
        "dishEndpoint.dishOriginFrom" => out(ip::dish_origin(args.maybe_text(0).as_deref())),
        "dishEndpoint.dishHandleUrlFrom" => out(ip::dish_handle_url(args.maybe_text(0).as_deref())),
        "routerEndpoint.routerAddressesFrom" => out(ip::router_addresses_from(&addresses(0)?)),
        "routerEndpoint.presetRouterAddress" => out(ip::preset_router_address(&args.text(0)?)),
        "routerEndpoint.routerOriginsFrom" => out(ip::router_origins_from(
            &addresses(0)?,
            args.maybe_text(1).as_deref(),
        )),

        "routerPresence.freshDownstreamRouterIds" => out(presence::fresh_downstream_router_ids(
            &args.value(0),
            args.number(1)?,
        )),
        "routerPresence.routerPresence" => {
            out(presence::router_presence(&args.value(0), args.number(1)?))
        }
        "routerPresence.isBypassedRole" => {
            let role = args.maybe_text(0);
            out(role.is_some_and(|role| presence::is_bypassed_role(&role)))
        }
        "routerPresence.routerSilenceExpected" => {
            let held: Option<RouterPresence> = args.get(0)?;
            out(held.is_some_and(RouterPresence::silence_expected))
        }

        "routerConfigUpdate.normalizeNameservers" => {
            out(router_config::normalize_nameservers(&addresses(0)?))
        }
        "routerConfigUpdate.meshNameRefusal" => {
            out(router_config::mesh_name_refusal(&args.text(0)?))
        }
        "routerConfigUpdate.buildMeshConfigs" => {
            let nodes = args.get(0)?;
            let built = router_config::build_mesh_configs(&nodes, &args.text(1)?, &args.text(2)?);
            out(built.map_err(failed)?)
        }
        "routerConfigUpdate.buildRouterConfigRequest" => {
            let context = args.get::<Option<_>>(2)?.unwrap_or_default();
            let (target, update) = (args.text(0)?, args.get(1)?);
            let built = router_config::build_router_config_request(&target, &update, &context);
            out(built.map_err(failed)?)
        }
        "routerClientUpdate.buildRouterPauseRequest" => {
            out(router_config::build_router_pause_request(
                &args.text(0)?,
                &args.value(1),
                args.get(2)?,
                args.get(3)?,
                &args.value(4),
            )
            .map_err(failed)?)
        }
        "routerClientUpdate.buildRouterRenameRequest" => {
            out(router_config::build_router_rename_request(
                &args.text(0)?,
                &args.value(1),
                args.get(2)?,
                &args.text(3)?,
                &args.value(4),
            )
            .map_err(failed)?)
        }
        "routerClientUpdate.clientIsHost" => {
            out(host::client_is_host(&args.value(0), &args.get(1)?))
        }
        // The fallback to this machine's own interfaces is not here to be compared.
        "hostNetworkIdentity.identityFromEnv" | "hostNetworkIdentity.resolveHostIdentity" => {
            out(host::identity_from_env(env))
        }
        "hostNetworkIdentity.routerSearchAddressesFromEnv" => {
            out(host::router_search_addresses_from_env(env))
        }

        "locale.isSupportedLocale" => {
            let locale = args.maybe_text(0);
            out(locale.is_some_and(|locale| localized::is_supported_locale(&locale)))
        }
        "locale.localeFromLanguageTags" => {
            let tags = args.list(0);
            let tags = tags.iter().filter_map(Value::as_str);
            out(localized::locale_from_language_tags(tags))
        }

        "alertDefinitions.firingSystemAlert" => {
            out(args.get::<AlertSpec>(0)?.firing_from(AlertSource::System))
        }
        "alertDefinitions.resolveAlerts" => out(resolve_alerts(
            &args.get::<Vec<_>>(0)?,
            args.get::<Option<_>>(1)?.as_ref(),
            args.get(2)?,
        )),
        "alertDefinitions.sortBySeverity" => {
            let mut states: Vec<_> = args.get(0)?;
            sort_by_severity(&mut states);
            out(states)
        }
        "alertEngine.AlertEngine" => {
            let made = made_with(args);
            let firing: Option<Vec<_>> = made.get(0)?;
            let mut held = AlertEngine::new(&firing.unwrap_or_default());
            script(args, |method, input| match method {
                "update" => out(held.update(&input.get(0)?)),
                "activeAlerts" => out(held.active_alerts()),
                "statusList" => out(held.status_list()),
                _ => Err(Failure::Unsupported),
            })
        }
        "alertNotification.notificationsRequested" => {
            out(args.get::<NotificationState>(0)?.requested())
        }
        "alertNotification.notificationsProblem" => {
            out(args.get::<NotificationState>(0)?.problem())
        }
        "alertNotification.NotificationThrottle" => {
            let made = made_with(args);
            let mut held = match made.0.is_empty() {
                true => NotificationThrottle::default(),
                false => NotificationThrottle::new(made.number(0)?),
            };
            script(args, |method, input| match method {
                "allow" => out(held.allow(&input.text(0)?, input.number(1)?)),
                _ => Err(Failure::Unsupported),
            })
        }
        _ => Err(Failure::Unsupported),
    }
}
