//! Local dish history export (CSV and JSON).
//! Reads only `history.db` — never exports login cookies, account details, IPs, MACs, or location.

use chrono::{DateTime, Local};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use uplook_core::latency_buckets::LatencyTotals;
use uplook_core::latency_summary::percentile;
use uplook_core::telemetry::canonical_cause;
use uplook_recorder::Store;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportDataset {
    #[default]
    DailySummary,
    Outages,
    SpeedTests,
    AllJson,
}

impl ExportDataset {
    pub const ALL: [(Self, &'static str); 4] = [
        (Self::DailySummary, "Daily summary"),
        (Self::Outages, "Outages & events"),
        (Self::SpeedTests, "Speed tests"),
        (Self::AllJson, "All history (JSON)"),
    ];

    pub fn slug(self) -> &'static str {
        match self {
            Self::DailySummary => "daily-summary",
            Self::Outages => "outages",
            Self::SpeedTests => "speed-tests",
            Self::AllJson => "history",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportFormat {
    #[default]
    Csv,
    Json,
}

impl ExportFormat {
    pub const ALL: [(Self, &'static str); 2] = [(Self::Csv, "CSV"), (Self::Json, "JSON")];

    pub fn ext(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DailyRow {
    date: String,
    energy_kwh: f64,
    down_gb: f64,
    up_gb: f64,
    typical_latency_ms: Option<f64>,
    p95_latency_ms: Option<f64>,
    sampled_seconds: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ArchivedMonthRow {
    month: String,
    energy_kwh: f64,
    down_gb: f64,
    up_gb: f64,
    typical_latency_ms: Option<f64>,
    p95_latency_ms: Option<f64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OutageRow {
    start: String,
    cause: String,
    duration_s: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SpeedTestRow {
    time: String,
    down_mbps: Option<f64>,
    up_mbps: Option<f64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FullHistoryExport {
    dish: String,
    exported_at: String,
    daily_summary: Vec<DailyRow>,
    archived_months: Vec<ArchivedMonthRow>,
    outages: Vec<OutageRow>,
    speed_tests: Vec<SpeedTestRow>,
}

/// RFC-4180 CSV escaping with spreadsheet formula-injection neutralization.
fn csv_escape(s: &str) -> String {
    let neutralized = if s.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{s}")
    } else {
        s.to_owned()
    };
    if neutralized.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", neutralized.replace('"', "\"\""))
    } else {
        neutralized
    }
}

fn safe_file_slug(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "dish".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn fmt_local_sec(sec: i64, fmt: &str) -> String {
    DateTime::from_timestamp(sec, 0).map_or_else(
        || sec.to_string(),
        |at| at.with_timezone(&Local).format(fmt).to_string(),
    )
}

fn fmt_local_ms(ms: f64) -> String {
    DateTime::from_timestamp_millis(ms as i64).map_or_else(
        || (ms as i64).to_string(),
        |at| at.with_timezone(&Local).to_rfc3339(),
    )
}

fn fmt_opt(v: Option<f64>, digits: usize) -> String {
    v.filter(|n| n.is_finite())
        .map_or_else(String::new, |n| format!("{n:.digits$}"))
}

fn read_daily_and_archived(
    store: &Store,
    dish_id: &str,
) -> Result<(Vec<DailyRow>, Vec<ArchivedMonthRow>), String> {
    let (energy, latency) = store
        .minutes(dish_id, i64::MIN, i64::MAX)
        .map_err(|e| format!("Could not read recorded minutes: {e}"))?;

    struct DayAcc {
        watt_seconds: f64,
        samples: f64,
        down_bits: f64,
        up_bits: f64,
        latency: LatencyTotals,
    }
    let mut days: BTreeMap<String, DayAcc> = BTreeMap::new();
    for em in energy {
        let day = fmt_local_sec(em.minute, "%Y-%m-%d");
        let acc = days.entry(day).or_insert_with(|| DayAcc {
            watt_seconds: 0.0,
            samples: 0.0,
            down_bits: 0.0,
            up_bits: 0.0,
            latency: LatencyTotals::default(),
        });
        acc.watt_seconds += em.watt_seconds;
        acc.samples += em.samples;
        acc.down_bits += em.downlink_bits.unwrap_or(0.0);
        acc.up_bits += em.uplink_bits.unwrap_or(0.0);
    }
    for lm in latency {
        let day = fmt_local_sec(lm.minute, "%Y-%m-%d");
        let acc = days.entry(day).or_insert_with(|| DayAcc {
            watt_seconds: 0.0,
            samples: 0.0,
            down_bits: 0.0,
            up_bits: 0.0,
            latency: LatencyTotals::default(),
        });
        acc.latency.add(&lm.totals);
    }

    let daily_rows = days
        .into_iter()
        .map(|(date, acc)| DailyRow {
            date,
            energy_kwh: acc.watt_seconds / 3_600_000.0,
            down_gb: acc.down_bits / 8.0 / 1_000_000_000.0,
            up_gb: acc.up_bits / 8.0 / 1_000_000_000.0,
            typical_latency_ms: percentile(&acc.latency.dish.bins, 0.5),
            p95_latency_ms: percentile(&acc.latency.dish.bins, 0.95),
            sampled_seconds: acc.samples,
        })
        .collect();

    let (em, lm) = store
        .months(dish_id)
        .map_err(|e| format!("Could not read archived months: {e}"))?;
    let mut lat_map = BTreeMap::new();
    for m in lm {
        lat_map.insert(m.month, m.totals);
    }
    let archived_months = em
        .into_iter()
        .map(|m| {
            let totals = lat_map.remove(&m.month).unwrap_or_default();
            ArchivedMonthRow {
                month: fmt_local_sec(m.month, "%Y-%m"),
                energy_kwh: m.watt_seconds / 3_600_000.0,
                down_gb: m.downlink_bits / 8.0 / 1_000_000_000.0,
                up_gb: m.uplink_bits / 8.0 / 1_000_000_000.0,
                typical_latency_ms: percentile(&totals.dish.bins, 0.5),
                p95_latency_ms: percentile(&totals.dish.bins, 0.95),
            }
        })
        .collect();

    Ok((daily_rows, archived_months))
}

pub fn suggested_filename(dish_name: &str, dataset: ExportDataset, format: ExportFormat) -> String {
    let effective_format = if dataset == ExportDataset::AllJson {
        ExportFormat::Json
    } else {
        format
    };
    let date_stamp = Local::now().format("%Y-%m-%d").to_string();
    format!(
        "uplook-{}-{}-{}.{}",
        safe_file_slug(dish_name),
        dataset.slug(),
        date_stamp,
        effective_format.ext()
    )
}

/// Build an export string from local `history.db`.
/// Returns `(suggested_filename, contents, row_count)`.
pub fn build_export(
    folder: &Path,
    dish_id: &str,
    dish_name: &str,
    dataset: ExportDataset,
    format: ExportFormat,
) -> Result<(String, String, usize), String> {
    let store = Store::open_readonly(folder)
        .map_err(|e| format!("Could not open history database: {e}"))?;
    let effective_format = if dataset == ExportDataset::AllJson {
        ExportFormat::Json
    } else {
        format
    };
    let filename = suggested_filename(dish_name, dataset, format);

    match dataset {
        ExportDataset::DailySummary => {
            let (daily, archived) = read_daily_and_archived(&store, dish_id)?;
            let count = daily.len() + archived.len();
            let content = match effective_format {
                ExportFormat::Csv => {
                    let mut out = String::from(
                        "period_type,period,energy_kwh,down_gb,up_gb,typical_latency_ms,p95_latency_ms,sampled_seconds\n",
                    );
                    for m in &archived {
                        out.push_str(&format!(
                            "month,{},{:.4},{:.4},{:.4},{},{},\n",
                            csv_escape(&m.month),
                            m.energy_kwh,
                            m.down_gb,
                            m.up_gb,
                            fmt_opt(m.typical_latency_ms, 1),
                            fmt_opt(m.p95_latency_ms, 1),
                        ));
                    }
                    for d in &daily {
                        out.push_str(&format!(
                            "day,{},{:.4},{:.4},{:.4},{},{},{:.0}\n",
                            csv_escape(&d.date),
                            d.energy_kwh,
                            d.down_gb,
                            d.up_gb,
                            fmt_opt(d.typical_latency_ms, 1),
                            fmt_opt(d.p95_latency_ms, 1),
                            d.sampled_seconds,
                        ));
                    }
                    out
                }
                ExportFormat::Json => {
                    #[derive(Serialize)]
                    #[serde(rename_all = "camelCase")]
                    struct Payload {
                        dish: String,
                        archived_months: Vec<ArchivedMonthRow>,
                        daily_summary: Vec<DailyRow>,
                    }
                    serde_json::to_string_pretty(&Payload {
                        dish: "Starlink Dish".to_owned(),
                        archived_months: archived,
                        daily_summary: daily,
                    })
                    .map_err(|e| format!("Could not format JSON: {e}"))?
                }
            };
            Ok((filename, content, count))
        }
        ExportDataset::Outages => {
            let events = store
                .events(dish_id)
                .map_err(|e| format!("Could not read outages: {e}"))?;
            let rows: Vec<OutageRow> = events
                .into_iter()
                .map(|e| OutageRow {
                    start: fmt_local_ms(e.start_ms),
                    cause: canonical_cause(&e.cause).to_owned(),
                    duration_s: e.duration_ms / 1000.0,
                })
                .collect();
            let count = rows.len();
            let content = match effective_format {
                ExportFormat::Csv => {
                    let mut out = String::from("start,cause,duration_s\n");
                    for r in &rows {
                        out.push_str(&format!(
                            "{},{},{:.1}\n",
                            csv_escape(&r.start),
                            csv_escape(&r.cause),
                            r.duration_s
                        ));
                    }
                    out
                }
                ExportFormat::Json => serde_json::to_string_pretty(&rows)
                    .map_err(|e| format!("Could not format JSON: {e}"))?,
            };
            Ok((filename, content, count))
        }
        ExportDataset::SpeedTests => {
            let tests = store
                .speed_tests(dish_id)
                .map_err(|e| format!("Could not read speed tests: {e}"))?;
            let rows: Vec<SpeedTestRow> = tests
                .into_iter()
                .map(|t| SpeedTestRow {
                    time: fmt_local_ms(t.at_ms),
                    down_mbps: t.down_mbps,
                    up_mbps: t.up_mbps,
                })
                .collect();
            let count = rows.len();
            let content = match effective_format {
                ExportFormat::Csv => {
                    let mut out = String::from("time,down_mbps,up_mbps\n");
                    for r in &rows {
                        out.push_str(&format!(
                            "{},{},{}\n",
                            csv_escape(&r.time),
                            fmt_opt(r.down_mbps, 2),
                            fmt_opt(r.up_mbps, 2),
                        ));
                    }
                    out
                }
                ExportFormat::Json => serde_json::to_string_pretty(&rows)
                    .map_err(|e| format!("Could not format JSON: {e}"))?,
            };
            Ok((filename, content, count))
        }
        ExportDataset::AllJson => {
            let (daily_summary, archived_months) = read_daily_and_archived(&store, dish_id)?;
            let outages: Vec<OutageRow> = store
                .events(dish_id)
                .map_err(|e| format!("Could not read outages: {e}"))?
                .into_iter()
                .map(|e| OutageRow {
                    start: fmt_local_ms(e.start_ms),
                    cause: canonical_cause(&e.cause).to_owned(),
                    duration_s: e.duration_ms / 1000.0,
                })
                .collect();
            let speed_tests: Vec<SpeedTestRow> = store
                .speed_tests(dish_id)
                .map_err(|e| format!("Could not read speed tests: {e}"))?
                .into_iter()
                .map(|t| SpeedTestRow {
                    time: fmt_local_ms(t.at_ms),
                    down_mbps: t.down_mbps,
                    up_mbps: t.up_mbps,
                })
                .collect();
            let count =
                daily_summary.len() + archived_months.len() + outages.len() + speed_tests.len();
            let content = serde_json::to_string_pretty(&FullHistoryExport {
                dish: "Starlink Dish".to_owned(),
                exported_at: Local::now().to_rfc3339(),
                daily_summary,
                archived_months,
                outages,
                speed_tests,
            })
            .map_err(|e| format!("Could not format JSON: {e}"))?;
            Ok((filename, content, count))
        }
    }
}

fn write_private_file(path: &Path, contents: &str, must_be_new: bool) -> Result<(), String> {
    let mut opts = OpenOptions::new();
    opts.write(true);
    if must_be_new {
        opts.create_new(true);
    } else {
        opts.create(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(path)
        .map_err(|e| format!("Could not create {}: {e}", path.display()))?;
    file.write_all(contents.as_bytes())
        .map_err(|e| format!("Could not write {}: {e}", path.display()))
}

#[cfg(target_os = "macos")]
pub fn pick_save_path(suggested_name: &str) -> Result<Option<PathBuf>, String> {
    use objc2_app_kit::{NSModalResponseOK, NSSavePanel};
    use objc2_foundation::{MainThreadMarker, NSString};

    let mtm = MainThreadMarker::new()
        .ok_or_else(|| "Save dialog must be opened on the main thread.".to_owned())?;
    let panel = NSSavePanel::savePanel(mtm);
    panel.setNameFieldStringValue(&NSString::from_str(suggested_name));
    if panel.runModal() != NSModalResponseOK {
        return Ok(None);
    }
    let url = panel
        .URL()
        .ok_or_else(|| "No destination was selected.".to_owned())?;
    let path_str = url
        .path()
        .ok_or_else(|| "Selected destination is not a local file path.".to_owned())?;
    Ok(Some(PathBuf::from(path_str.to_string())))
}

#[cfg(target_os = "macos")]
pub fn write_export_to_path(path: &Path, contents: &str) -> Result<(), String> {
    write_private_file(path, contents, false)
}

#[cfg(not(target_os = "macos"))]
pub fn save_export(suggested_name: &str, contents: &str) -> Result<Option<PathBuf>, String> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| "Could not find your Downloads or Home folder.".to_owned())?;
    let downloads = home.join("Downloads");
    let dir = if downloads.is_dir() { downloads } else { home };

    let (stem, ext) = match suggested_name.rsplit_once('.') {
        Some((s, e)) => (s, e),
        None => (suggested_name, "txt"),
    };
    let mut path = dir.join(format!("{stem}.{ext}"));
    let mut n = 2u32;
    while path.exists() {
        path = dir.join(format!("{stem}-{n}.{ext}"));
        n += 1;
        if n > 999 {
            return Err("Too many exported files with the same name.".into());
        }
    }
    write_private_file(&path, contents, true)?;
    Ok(Some(path))
}

/// Period selector for the redacted monthly health report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportPeriod {
    Last30Days,
    Month { year: i32, month: u32 },
}

impl ReportPeriod {
    pub fn label(self) -> String {
        match self {
            Self::Last30Days => "Last 30 days".to_owned(),
            Self::Month { year, month } => {
                let name = month_name(month);
                format!("{name} {year}")
            }
        }
    }

    fn slug(self) -> String {
        match self {
            Self::Last30Days => "last-30-days".to_owned(),
            Self::Month { year, month } => format!("{year:04}-{month:02}"),
        }
    }
}

fn month_name(month: u32) -> &'static str {
    match month {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        12 => "December",
        _ => "Month",
    }
}

/// Return distinct `(year, month)` periods present in local `history.db`, newest first.
pub fn available_report_months(folder: &Path, dish_id: &str) -> Vec<(i32, u32)> {
    use chrono::Datelike;
    let Ok(store) = Store::open_readonly(folder) else {
        return Vec::new();
    };
    let mut set = std::collections::BTreeSet::new();
    if let Ok(timestamps) = store.recorded_month_keys(dish_id) {
        for ts in timestamps {
            if let Some(dt) = DateTime::from_timestamp(ts, 0) {
                let loc = dt.with_timezone(&Local);
                set.insert((loc.year(), loc.month()));
            }
        }
    }
    set.into_iter().rev().collect()
}

fn period_bounds_sec(period: ReportPeriod) -> (i64, i64) {
    use chrono::{NaiveDate, TimeZone};
    let local_midnight_sec = |date: NaiveDate| -> Option<i64> {
        let midnight = date.and_hms_opt(0, 0, 0)?;
        Local
            .from_local_datetime(&midnight)
            .earliest()
            .or_else(|| {
                Local
                    .from_local_datetime(&(midnight + chrono::Duration::hours(1)))
                    .earliest()
            })
            .or_else(|| Local.from_local_datetime(&midnight).latest())
            .map(|dt| dt.timestamp())
    };
    match period {
        ReportPeriod::Last30Days => {
            let end = Local::now().timestamp();
            let start = end - 30 * 86_400;
            (start, end)
        }
        ReportPeriod::Month { year, month } => {
            let start_date = NaiveDate::from_ymd_opt(year, month, 1)
                .unwrap_or_else(|| Local::now().date_naive());
            let (ny, nm) = if month == 12 {
                (year + 1, 1)
            } else {
                (year, month + 1)
            };
            let end_date = NaiveDate::from_ymd_opt(ny, nm, 1).unwrap_or(start_date);
            let start_sec = local_midnight_sec(start_date).unwrap_or(0);
            let end_sec = local_midnight_sec(end_date).unwrap_or(i64::MAX / 2);
            (start_sec, end_sec)
        }
    }
}

fn format_duration_plain(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    if total < 60 {
        format!("{total}s")
    } else if total < 3600 {
        format!("{}m {}s", total / 60, total % 60)
    } else {
        format!("{}h {}m", total / 3600, (total % 3600) / 60)
    }
}

/// Build a redacted plain-text health report from local `history.db`.
/// Never includes dish ID, serial, account ID, IP, MAC, location, WiFi names, or device names.
pub fn build_health_report(
    folder: &Path,
    dish_id: &str,
    dish_label: &str,
    period: ReportPeriod,
) -> Result<String, String> {
    let store = Store::open_readonly(folder)
        .map_err(|e| format!("Could not open history database: {e}"))?;
    let (start_sec, end_sec) = period_bounds_sec(period);
    let start_ms = start_sec as f64 * 1000.0;
    let end_ms = end_sec as f64 * 1000.0;

    let (energy, latency) = store
        .minutes(dish_id, start_sec, end_sec)
        .map_err(|e| format!("Could not read recorded minutes: {e}"))?;

    let mut watt_seconds = 0.0_f64;
    let mut down_bits = 0.0_f64;
    let mut up_bits = 0.0_f64;
    let mut sampled_seconds = 0.0_f64;
    for em in &energy {
        watt_seconds += em.watt_seconds;
        sampled_seconds += em.samples;
        down_bits += em.downlink_bits.unwrap_or(0.0);
        up_bits += em.uplink_bits.unwrap_or(0.0);
    }
    let mut lat_totals = LatencyTotals::default();
    for lm in &latency {
        lat_totals.add(&lm.totals);
    }
    // Always merge matching archived month rows; compact_old_months deletes folded minutes
    // in the same transaction, so minute and month rows are disjoint.
    if let ReportPeriod::Month { .. } = period
        && let Ok((em_list, lm_list)) = store.months(dish_id)
    {
        for (em, lm) in em_list.into_iter().zip(lm_list) {
            if em.month >= start_sec && em.month < end_sec {
                watt_seconds += em.watt_seconds;
                sampled_seconds += em.samples;
                down_bits += em.downlink_bits;
                up_bits += em.uplink_bits;
                lat_totals.add(&lm.totals);
            }
        }
    }

    let events = store
        .events(dish_id)
        .map_err(|e| format!("Could not read outages: {e}"))?;
    let mut outage_count = 0usize;
    let mut outage_s = 0.0_f64;
    let mut by_cause: BTreeMap<String, (usize, f64)> = BTreeMap::new();
    let mut sleep_count = 0usize;
    let mut sleep_s = 0.0_f64;
    for ev in &events {
        if ev.start_ms < start_ms || ev.start_ms >= end_ms {
            continue;
        }
        let cause = canonical_cause(&ev.cause);
        if cause == "SLEEPING" {
            sleep_count += 1;
            sleep_s += ev.duration_ms / 1000.0;
            continue;
        }
        if uplook_core::telemetry::outage_event_kind(&ev.cause)
            != uplook_core::telemetry::EventKind::Outage
        {
            continue;
        }
        let dur_s = ev.duration_ms / 1000.0;
        outage_count += 1;
        outage_s += dur_s;
        let entry = by_cause.entry(cause.to_owned()).or_insert((0, 0.0));
        entry.0 += 1;
        entry.1 += dur_s;
    }

    let speed_tests: Vec<_> = store
        .speed_tests(dish_id)
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t.at_ms >= start_ms && t.at_ms < end_ms)
        .collect();

    let firmware: Vec<_> = store
        .firmware_history(dish_id)
        .unwrap_or_default()
        .into_iter()
        .filter(|f| f.at_ms as f64 >= start_ms && (f.at_ms as f64) < end_ms)
        .collect();

    let energy_prefs = uplook_recorder::energy_prefs::load(folder)
        .dishes
        .remove(dish_id)
        .unwrap_or_default();

    let _ = dish_label;
    let label = "Starlink Dish";
    let generated = Local::now().format("%Y-%m-%d %H:%M").to_string();
    let kwh = watt_seconds / 3_600_000.0;
    let down_gb = down_bits / 8.0 / 1_000_000_000.0;
    let up_gb = up_bits / 8.0 / 1_000_000_000.0;

    let mut out = String::new();
    out.push_str("Uplook Health Report (Redacted)\n");
    out.push_str("===============================\n");
    out.push_str(&format!("Dish: {label}\n"));
    out.push_str(&format!("Period: {}\n", period.label()));
    out.push_str(&format!("Generated: {generated}\n\n"));

    if sampled_seconds <= 0.0 && outage_count == 0 && speed_tests.is_empty() {
        out.push_str("No recorded history found for this period.\n");
    } else {
        out.push_str("Reliability & Latency\n");
        out.push_str("---------------------\n");
        let span_s = (end_sec - start_sec).max(1) as f64;
        if sampled_seconds > 0.0 {
            let coverage = (sampled_seconds / span_s * 100.0).clamp(0.0, 100.0);
            out.push_str(&format!(
                "Recorded time: {} ({coverage:.1}% of period)\n",
                format_duration_plain(sampled_seconds)
            ));
            let uptime_pct =
                ((sampled_seconds - outage_s).max(0.0) / sampled_seconds * 100.0).clamp(0.0, 100.0);
            out.push_str(&format!(
                "Estimated availability (excluding scheduled sleep): {uptime_pct:.2}%\n"
            ));
        }
        out.push_str(&format!(
            "Outages: {outage_count} ({})\n",
            format_duration_plain(outage_s)
        ));
        for (cause, (n, s)) in by_cause {
            out.push_str(&format!(
                "  - {cause}: {n} ({})\n",
                format_duration_plain(s)
            ));
        }
        if sleep_count > 0 {
            out.push_str(&format!(
                "Scheduled sleep: {sleep_count} session(s), {}\n",
                format_duration_plain(sleep_s)
            ));
        }
        let p50 = percentile(&lat_totals.dish.bins, 0.5);
        let p95 = percentile(&lat_totals.dish.bins, 0.95);
        if let (Some(med), Some(hi)) = (p50, p95) {
            out.push_str(&format!("Latency: {med:.0} ms typical, {hi:.0} ms p95\n"));
        } else {
            out.push_str("Latency: No samples recorded\n");
        }

        out.push_str("\nData & Energy\n");
        out.push_str("-------------\n");
        out.push_str(&format!(
            "Data: {down_gb:.2} GB down / {up_gb:.2} GB up ({:.2} GB total)\n",
            down_gb + up_gb
        ));
        if let Some(cost) = uplook_recorder::energy_prefs::format_cost(kwh, &energy_prefs) {
            out.push_str(&format!("Energy: {kwh:.2} kWh (est. {cost})\n"));
        } else {
            out.push_str(&format!("Energy: {kwh:.2} kWh\n"));
        }

        out.push_str("\nSpeed Tests\n");
        out.push_str("-----------\n");
        if speed_tests.is_empty() {
            out.push_str("No speed tests recorded in this period.\n");
        } else {
            let mut downs: Vec<f64> = speed_tests.iter().filter_map(|t| t.down_mbps).collect();
            let mut ups: Vec<f64> = speed_tests.iter().filter_map(|t| t.up_mbps).collect();
            downs.sort_by(f64::total_cmp);
            ups.sort_by(f64::total_cmp);
            out.push_str(&format!("Tests run: {}\n", speed_tests.len()));
            if !downs.is_empty() {
                let med = downs[downs.len() / 2];
                out.push_str(&format!(
                    "Download: {med:.1} Mbps median ({:.1}–{:.1} Mbps)\n",
                    downs[0],
                    downs[downs.len() - 1]
                ));
            }
            if !ups.is_empty() {
                let med = ups[ups.len() / 2];
                out.push_str(&format!(
                    "Upload: {med:.1} Mbps median ({:.1}–{:.1} Mbps)\n",
                    ups[0],
                    ups[ups.len() - 1]
                ));
            }
        }

        if !firmware.is_empty() {
            out.push_str("\nFirmware Seen\n");
            out.push_str("-------------\n");
            for fw in firmware {
                let kind_lbl = if fw.kind == "router" {
                    "Router"
                } else {
                    "Dish"
                };
                out.push_str(&format!(
                    "  - {}: {} {}\n",
                    fmt_local_ms(fw.at_ms as f64),
                    kind_lbl,
                    fw.version
                ));
            }
        }
    }

    out.push_str("\nPrivacy: Redacted locally. Contains no dish ID, serial number, account ID, IP/MAC addresses, location, WiFi names, or device names.\n");
    Ok(out)
}

type ReportBuildResult = (Option<Vec<(i32, u32)>>, Result<String, String>);

/// Reusable modal for previewing, copying, and saving a redacted monthly health report.
#[derive(Default)]
pub struct HealthReportModal {
    open: bool,
    folder: Option<PathBuf>,
    dish_id: Option<String>,
    dish_label: String,
    period: Option<ReportPeriod>,
    months: Vec<(i32, u32)>,
    months_loaded: bool,
    preview: String,
    error: Option<String>,
    status: Option<(bool, String)>,
    rx: Option<std::sync::mpsc::Receiver<ReportBuildResult>>,
    busy: bool,
}

impl HealthReportModal {
    pub fn open(&mut self, folder: PathBuf, dish_id: String, dish_label: String) {
        self.months.clear();
        self.months_loaded = false;
        self.folder = Some(folder);
        self.dish_id = Some(dish_id);
        self.dish_label = dish_label;
        self.period = Some(ReportPeriod::Last30Days);
        self.preview.clear();
        self.error = None;
        self.status = None;
        self.rx = None;
        self.busy = false;
        self.open = true;
    }

    pub fn show(&mut self, ctx: &eframe::egui::Context) {
        use crate::look::{
            critical, good, muted, outline, outlined_button, primary_button, surface, text,
        };
        use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};

        if !self.open {
            return;
        }
        if let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok((months, Ok(report))) => {
                    if let Some(months) = months {
                        self.months = months;
                        self.months_loaded = true;
                    }
                    self.preview = report;
                    self.error = None;
                    self.rx = None;
                    self.busy = false;
                }
                Ok((months, Err(err))) => {
                    if let Some(months) = months {
                        self.months = months;
                        self.months_loaded = true;
                    }
                    self.error = Some(err);
                    self.rx = None;
                    self.busy = false;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.rx = None;
                    self.busy = false;
                }
            }
        }
        let period = self.period.unwrap_or(ReportPeriod::Last30Days);
        if self.preview.is_empty() && self.error.is_none() && !self.busy {
            self.start_build(ctx, period);
        }

        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("health_report_modal"))
            .frame(
                egui::Frame::new()
                    .fill(surface())
                    .stroke(Stroke::new(1.0, outline().gamma_multiply(0.7)))
                    .corner_radius(CornerRadius::same(18))
                    .inner_margin(Margin::same(20)),
            )
            .show(ctx, |ui| {
                ui.set_width(560.0);
                ui.label(
                    RichText::new("Monthly health report")
                        .size(18.0)
                        .strong()
                        .color(text()),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "Redacted summary with no dish ID, serial number, account ID, IP/MAC addresses, location, WiFi names, or device names.",
                    )
                    .color(muted())
                    .size(12.0),
                );
                ui.add_space(10.0);

                let mut next_period = period;
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Period:").color(muted()).size(12.5));
                    egui::ComboBox::from_id_salt("health_report_period")
                        .selected_text(period.label())
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut next_period,
                                ReportPeriod::Last30Days,
                                "Last 30 days",
                            );
                            for &(y, m) in &self.months {
                                let p = ReportPeriod::Month { year: y, month: m };
                                ui.selectable_value(&mut next_period, p, p.label());
                            }
                        });
                });
                if next_period != period {
                    self.period = Some(next_period);
                    self.status = None;
                    self.start_build(ctx, next_period);
                }

                ui.add_space(8.0);
                if self.busy {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new("Building report…").color(muted()).size(12.5));
                    });
                } else if let Some(err) = &self.error {
                    ui.label(RichText::new(err).color(critical()).size(12.5));
                } else {
                    egui::ScrollArea::vertical()
                        .max_height(300.0)
                        .show(ui, |ui| {
                            let mut text_buf = self.preview.clone();
                            ui.add(
                                egui::TextEdit::multiline(&mut text_buf)
                                    .font(egui::TextStyle::Monospace)
                                    .desired_width(f32::INFINITY)
                                    .desired_rows(14)
                                    .interactive(true),
                            );
                        });
                }

                if let Some((ok, msg)) = &self.status {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(msg)
                            .color(if *ok { good() } else { critical() })
                            .size(12.0),
                    );
                }

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let ready = !self.busy && !self.preview.is_empty();
                        if ui
                            .add_enabled(ready, egui::Button::new("Copy"))
                            .clicked()
                        {
                            ctx.copy_text(self.preview.clone());
                            self.status = Some((true, "Copied redacted report to clipboard.".into()));
                        }
                        if ready && primary_button(ui, "Save…").clicked() {
                            let suggested = format!(
                                "uplook-health-report-{}.txt",
                                period.slug()
                            );
                            #[cfg(target_os = "macos")]
                            match pick_save_path(&suggested) {
                                Ok(Some(path)) => match write_export_to_path(&path, &self.preview) {
                                    Ok(()) => {
                                        self.status = Some((
                                            true,
                                            format!("Saved to {}.", path.display()),
                                        ));
                                    }
                                    Err(err) => self.status = Some((false, err)),
                                },
                                Ok(None) => {}
                                Err(err) => self.status = Some((false, err)),
                            }
                            #[cfg(not(target_os = "macos"))]
                            match save_export(&suggested, &self.preview) {
                                Ok(Some(path)) => {
                                    self.status = Some((
                                        true,
                                        format!("Saved to {}.", path.display()),
                                    ));
                                }
                                Ok(None) => {}
                                Err(err) => self.status = Some((false, err)),
                            }
                        }
                        if outlined_button(ui, "Close").clicked() {
                            close = true;
                        }
                    });
                });
            });
        if close || modal.should_close() {
            self.open = false;
            self.rx = None;
            self.busy = false;
        }
    }

    fn start_build(&mut self, ctx: &eframe::egui::Context, period: ReportPeriod) {
        let (Some(folder), Some(dish_id)) = (self.folder.clone(), self.dish_id.clone()) else {
            return;
        };
        let label = self.dish_label.clone();
        let need_months = !self.months_loaded;
        let (tx, rx) = std::sync::mpsc::channel();
        self.rx = Some(rx);
        self.busy = true;
        self.preview.clear();
        self.error = None;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let months = need_months.then(|| available_report_months(&folder, &dish_id));
            let report = build_health_report(&folder, &dish_id, &label, period);
            let _ = tx.send((months, report));
            ctx.request_repaint();
        });
    }
}
