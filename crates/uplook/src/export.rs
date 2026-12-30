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
                        dish: dish_name.to_owned(),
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
                dish: dish_name.to_owned(),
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
