//! The history on disk. One process writes while others read.

use rusqlite::{Connection, OptionalExtension, Result, params};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;
use uplook_core::alignment::alignment;
use uplook_core::energy_buckets::{
    MinuteBucket, MonthBucket, fold_minutes_to_months as fold_energy_months,
    minute_retention_start_sec,
};
use uplook_core::insights::{Aim, MOVED_DEG, Move};
use uplook_core::latency_buckets::{
    LatencyMinuteBucket, LatencyMonthBucket, LatencyTotals,
    fold_minutes_to_months as fold_latency_months,
};
use uplook_core::telemetry::{OutageEvent, TelemetrySample, canonical_cause};

/// Seconds are kept for the charts' longest range, everything else for longer.
const SAMPLES_KEPT_MS: f64 = 6.0 * 3_600_000.0;
const SKY_KEPT_MS: f64 = 7.0 * 86_400_000.0;
/// Minutes are kept apart for this long, more than any chart cuts finer than a day.
/// Older ones are added up by the hour, which loses nothing the charts show.
const MINUTES_KEPT_MS: f64 = 90.0 * 86_400_000.0;
/// At most this much is added up at once, so that a long history does not hold up the app.
const SUMMARIZED_AT_ONCE_SEC: i64 = 7 * 86_400;
const SUMMARIZED_TO: &str = "minutes summarized to ";
const TOLD_MOVE: &str = "moved by hand ";
const EVENTS_KEPT_MS: f64 = 366.0 * 86_400_000.0;
const CLIENT_SPEED_KEPT_MS: f64 = 24.0 * 3_600_000.0;

/// One five-minute speed sample for a single device on a dish's router.
#[derive(Debug, Clone, Copy)]
pub struct ClientSpeedPoint {
    pub at_ms: i64,
    pub down_mbps: f64,
    pub up_mbps: f64,
}

/// One finished speed test. A direction the router did not report is left out.
#[derive(Debug, Clone, Copy)]
pub struct SpeedTestResult {
    pub at_ms: f64,
    pub down_mbps: Option<f64>,
    pub up_mbps: Option<f64>,
}

/// One recorded firmware version span for a dish or its main router.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirmwareEntry {
    pub kind: String,
    pub at_ms: i64,
    pub seen_ms: i64,
    pub version: String,
}

/// One calendar day of byte usage for a device on a dish's router.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientDailyUsage {
    pub day: String,
    pub down_gb: f64,
    pub up_gb: f64,
}

/// One rule action logged for a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleLogEntry {
    pub at_ms: i64,
    pub action: String,
    pub detail: String,
}

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
CREATE TABLE IF NOT EXISTS sample (
    dish TEXT, at_ms INTEGER, latency_ms REAL, drop_rate REAL,
    down_bps REAL, up_bps REAL, power_w REAL,
    PRIMARY KEY (dish, at_ms)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS minute (
    dish TEXT, minute INTEGER, watt_seconds REAL, samples REAL,
    down_bits REAL, up_bits REAL, latency TEXT,
    PRIMARY KEY (dish, minute)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS event (
    dish TEXT, start_ms INTEGER, cause TEXT, duration_ms REAL, detail TEXT,
    PRIMARY KEY (dish, start_ms, cause)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS sky (
    dish TEXT, taken_ms INTEGER, size INTEGER, max_theta REAL, frame TEXT, cells BLOB,
    PRIMARY KEY (dish, taken_ms)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS note (name TEXT PRIMARY KEY, value TEXT) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS notified (
    key TEXT PRIMARY KEY,
    at_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS aim (
    dish TEXT, at_ms INTEGER, seen_ms INTEGER, azimuth REAL, elevation REAL,
    PRIMARY KEY (dish, at_ms)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS speed_test (
    dish TEXT, at_ms INTEGER, down_mbps REAL, up_mbps REAL,
    PRIMARY KEY (dish, at_ms)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS month (
    dish TEXT, month INTEGER, watt_seconds REAL, samples REAL,
    down_bits REAL, up_bits REAL, latency TEXT,
    PRIMARY KEY (dish, month)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS client_speed (
    dish TEXT, client_key TEXT, at_ms INTEGER, down_mbps REAL, up_mbps REAL,
    PRIMARY KEY (dish, client_key, at_ms)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS firmware (
    dish TEXT, kind TEXT, at_ms INTEGER, seen_ms INTEGER, version TEXT,
    PRIMARY KEY (dish, kind, at_ms)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS client_daily (
    dish TEXT, client_key TEXT, day TEXT, rx_bytes REAL, tx_bytes REAL,
    PRIMARY KEY (dish, client_key, day)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS rule_log (
    dish TEXT, client_key TEXT, at_ms INTEGER, action TEXT, detail TEXT,
    PRIMARY KEY (dish, client_key, at_ms, action)
) WITHOUT ROWID;
";

pub(crate) struct ClientDailyBatch<'a> {
    pub day: &'a str,
    pub cutoff_day: &'a str,
    pub deltas: &'a [(String, f64, f64)],
}

pub struct Store(Connection);

/// One hourly copy of the dish's obstruction map, a byte to a cell.
#[derive(Clone)]
pub struct SkySnapshot {
    pub taken_ms: f64,
    size: usize,
    max_theta: Option<f64>,
    frame: Option<String>,
    cells: Vec<u8>,
}

/// Marks a cell the dish has not looked at.
const UNSEEN: u8 = 255;
const FULL: f64 = 254.0;

impl SkySnapshot {
    fn of(map: &Value, taken_ms: f64) -> Option<Self> {
        let size = usize::try_from(map["numRows"].as_u64()?).ok()?;
        let cells = map["snr"].as_array()?;
        let pack = |cell: &Value| match cell.as_f64() {
            Some(clear) if clear >= 0.0 => (clear.min(1.0) * FULL).round() as u8,
            _ => UNSEEN,
        };
        let expected_len = size.checked_mul(size)?;
        (size > 0 && cells.len() == expected_len).then(|| Self {
            taken_ms,
            size,
            max_theta: map["maxThetaDeg"].as_f64(),
            frame: map["mapReferenceFrame"].as_str().map(str::to_owned),
            cells: cells.iter().map(pack).collect(),
        })
    }

    /// In the form the dish sends.
    pub fn map(&self) -> Value {
        let cells = self.cells.iter().map(|cell| match *cell {
            UNSEEN => -1.0,
            clear => f64::from(clear) / FULL,
        });
        json!({
            "numRows": self.size,
            "numCols": self.size,
            "maxThetaDeg": self.max_theta,
            "mapReferenceFrame": self.frame,
            "snr": cells.collect::<Vec<_>>(),
        })
    }
}

impl Store {
    pub fn open(folder: &Path) -> Result<Self> {
        let db_path = folder.join("history.db");
        let store = Connection::open(&db_path)?;
        store.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA,
            false,
        )?;
        store.busy_timeout(Duration::from_secs(5))?;
        store.execute_batch(SCHEMA)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for name in ["history.db", "history.db-wal", "history.db-shm"] {
                let p = folder.join(name);
                if p.exists() {
                    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600));
                }
            }
        }
        Ok(Self(store))
    }

    /// Open `history.db` read-only without running schema DDL or acquiring write locks.
    pub fn open_readonly(folder: &Path) -> Result<Self> {
        use rusqlite::OpenFlags;
        let db_path = folder.join("history.db");
        let store = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        store.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA,
            false,
        )?;
        store.busy_timeout(Duration::from_secs(5))?;
        Ok(Self(store))
    }

    /// Everything one read of a dish taught, or none of it.
    pub(crate) fn record(
        &mut self,
        dish: &str,
        samples: &[TelemetrySample],
        energy: &[MinuteBucket],
        latency: &[LatencyMinuteBucket],
        events: &[OutageEvent],
    ) -> Result<()> {
        let change = self.0.transaction()?;
        {
            let mut add =
                change.prepare_cached("INSERT OR REPLACE INTO sample VALUES (?,?,?,?,?,?,?)")?;
            for s in samples {
                add.execute(params![
                    dish,
                    s.timestamp_ms.round() as i64,
                    s.latency_ms,
                    Some(s.drop_rate).filter(|rate| rate.is_finite()),
                    s.downlink_bps,
                    s.uplink_bps,
                    s.power_w
                ])?;
            }
            // Both folds see the same samples, so their minutes pair up.
            let mut add =
                change.prepare_cached("INSERT OR REPLACE INTO minute VALUES (?,?,?,?,?,?,?)")?;
            for (energy, latency) in energy.iter().zip(latency) {
                add.execute(params![
                    dish,
                    energy.minute,
                    energy.watt_seconds,
                    energy.samples,
                    energy.downlink_bits,
                    energy.uplink_bits,
                    serde_json::to_string(&latency.totals).unwrap_or_default()
                ])?;
            }
            // An event still going on is reported again, longer.
            let mut add = change.prepare_cached(
                "INSERT INTO event VALUES (?,?,?,?,?) ON CONFLICT DO UPDATE
                 SET duration_ms = excluded.duration_ms, detail = excluded.detail
                 WHERE excluded.duration_ms > duration_ms",
            )?;
            for event in events {
                add.execute(params![
                    dish,
                    event.start_ms as i64,
                    canonical_cause(&event.cause),
                    event.duration_ms,
                    serde_json::to_string(event).unwrap_or_default()
                ])?;
            }
            let now = crate::now_ms();
            change.execute(
                "DELETE FROM sample WHERE dish = ? AND at_ms < ?",
                params![dish, (now - SAMPLES_KEPT_MS) as i64],
            )?;
            change.execute(
                "DELETE FROM event WHERE dish = ? AND start_ms < ?",
                params![dish, (now - EVENTS_KEPT_MS) as i64],
            )?;
        }
        change.commit()
    }

    pub fn samples(&self, dish: &str, since_ms: f64) -> Result<Vec<TelemetrySample>> {
        let mut find = match self.0.prepare_cached(
            "SELECT at_ms, latency_ms, drop_rate, down_bps, up_bps, power_w
             FROM sample WHERE dish = ? AND at_ms >= ? ORDER BY at_ms",
        ) {
            Ok(stmt) => stmt,
            Err(err) if is_no_such_table(&err) => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let rows = find.query_map(params![dish, since_ms as i64], |row| {
            Ok(TelemetrySample {
                timestamp_ms: row.get::<_, i64>(0)? as f64,
                latency_ms: row.get(1)?,
                drop_rate: row.get::<_, Option<f64>>(2)?.unwrap_or(f64::NAN),
                downlink_bps: row.get(3)?,
                uplink_bps: row.get(4)?,
                power_w: row.get(5)?,
                router_latency_ms: None,
                router_ping_success_percent: None,
            })
        })?;
        rows.collect()
    }

    pub fn minutes(
        &self,
        dish: &str,
        from_sec: i64,
        to_sec: i64,
    ) -> Result<(Vec<MinuteBucket>, Vec<LatencyMinuteBucket>)> {
        let mut find = match self.0.prepare_cached(
            "SELECT minute, watt_seconds, samples, down_bits, up_bits, latency
             FROM minute WHERE dish = ? AND minute >= ? AND minute < ? ORDER BY minute",
        ) {
            Ok(stmt) => stmt,
            Err(err) if is_no_such_table(&err) => return Ok((Vec::new(), Vec::new())),
            Err(err) => return Err(err),
        };
        let rows = find.query_map(params![dish, from_sec, to_sec], |row| {
            let minute = row.get(0)?;
            let totals: LatencyTotals =
                serde_json::from_str(row.get_ref(5)?.as_str()?).unwrap_or_default();
            Ok((
                MinuteBucket {
                    minute,
                    watt_seconds: row.get(1)?,
                    samples: row.get(2)?,
                    downlink_bits: row.get(3)?,
                    uplink_bits: row.get(4)?,
                },
                LatencyMinuteBucket { minute, totals },
            ))
        })?;
        rows.collect()
    }

    /// Return integer Unix timestamps present in `minute` and `month` for `dish` without parsing JSON.
    pub fn recorded_month_keys(&self, dish: &str) -> Result<Vec<i64>> {
        let mut ts = Vec::new();
        for sql in [
            "SELECT minute FROM minute WHERE dish = ?",
            "SELECT month FROM month WHERE dish = ?",
        ] {
            let mut stmt = match self.0.prepare_cached(sql) {
                Ok(stmt) => stmt,
                Err(err) if is_no_such_table(&err) => continue,
                Err(err) => return Err(err),
            };
            let rows = stmt.query_map([dish], |row| row.get::<_, i64>(0))?;
            for row in rows {
                ts.push(row?);
            }
        }
        Ok(ts)
    }

    /// Replace each old 15-minute span's minutes with one row so local time zones stay accurate.
    pub(crate) fn summarize_old_minutes(&mut self, dish: &str, now_ms: f64) -> Result<()> {
        let bucket = |sec: i64| sec.div_euclid(900) * 900;
        let keep_from = bucket(((now_ms - MINUTES_KEPT_MS) / 1000.0) as i64);
        let mark = format!("{SUMMARIZED_TO}{dish}");
        let from: Option<i64> = match self.noted(&mark)?.and_then(|text| text.parse().ok()) {
            Some(done) => Some(done),
            None => self.0.query_row(
                "SELECT MIN(minute) FROM minute WHERE dish = ?",
                [dish],
                |row| row.get(0),
            )?,
        };
        let Some(from) = from.map(bucket) else {
            return Ok(());
        };
        let to = keep_from.min(from + SUMMARIZED_AT_ONCE_SEC);
        if from >= to {
            return Ok(());
        }
        let (energy, latency) = self.minutes(dish, from, to)?;
        let change = self.0.transaction()?;
        change.execute(
            "DELETE FROM minute WHERE dish = ? AND minute >= ? AND minute < ?",
            params![dish, from, to],
        )?;
        let rows: Vec<_> = energy.iter().zip(&latency).collect();
        for rows in rows.chunk_by(|a, b| bucket(a.0.minute) == bucket(b.0.minute)) {
            let mut sum = MinuteBucket {
                minute: bucket(rows[0].0.minute),
                watt_seconds: 0.0,
                samples: 0.0,
                downlink_bits: None,
                uplink_bits: None,
            };
            let mut totals = LatencyTotals::default();
            for (energy, latency) in rows {
                sum.watt_seconds += energy.watt_seconds;
                sum.samples += energy.samples;
                let both = |a: Option<f64>, b: Option<f64>| match (a, b) {
                    (Some(a), Some(b)) => Some(a + b),
                    (a, b) => a.or(b),
                };
                sum.downlink_bits = both(sum.downlink_bits, energy.downlink_bits);
                sum.uplink_bits = both(sum.uplink_bits, energy.uplink_bits);
                totals.add(&latency.totals);
            }
            change.execute(
                "INSERT OR REPLACE INTO minute VALUES (?,?,?,?,?,?,?)",
                params![
                    dish,
                    sum.minute,
                    sum.watt_seconds,
                    sum.samples,
                    sum.downlink_bits,
                    sum.uplink_bits,
                    serde_json::to_string(&totals).unwrap_or_default()
                ],
            )?;
        }
        change.execute(
            "INSERT OR REPLACE INTO note VALUES (?,?)",
            params![mark, to.to_string()],
        )?;
        change.commit()
    }

    /// Fold minutes older than the one-year retention start into monthly summary rows.
    /// Merges with any existing row for the same month in one transaction before deleting
    /// the folded minutes.
    pub(crate) fn compact_old_months(&mut self, dish: &str, now_ms: f64) -> Result<()> {
        let cutoff = minute_retention_start_sec(now_ms as i64);
        let (energy, latency) = self.minutes(dish, i64::MIN, cutoff)?;
        if energy.is_empty() && latency.is_empty() {
            return Ok(());
        }
        let energy_months = fold_energy_months(&energy);
        let latency_months = fold_latency_months(&latency);
        let mut lat_by_month = std::collections::HashMap::with_capacity(latency_months.len());
        for lm in latency_months {
            lat_by_month.insert(lm.month, lm.totals);
        }

        let change = self.0.transaction()?;
        for em in energy_months {
            let existing: Option<(f64, f64, f64, f64, String)> = change
                .query_row(
                    "SELECT watt_seconds, samples, down_bits, up_bits, latency
                     FROM month WHERE dish = ? AND month = ?",
                    params![dish, em.month],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .optional()?;
            let mut watt_seconds = em.watt_seconds;
            let mut samples = em.samples;
            let mut down_bits = em.downlink_bits;
            let mut up_bits = em.uplink_bits;
            let mut totals = lat_by_month.remove(&em.month).unwrap_or_default();
            if let Some((ew, es, ed, eu, elat)) = existing {
                watt_seconds += ew;
                samples += es;
                down_bits += ed;
                up_bits += eu;
                let mut prev: LatencyTotals = serde_json::from_str(&elat).unwrap_or_default();
                prev.add(&totals);
                totals = prev;
            }
            change.execute(
                "INSERT OR REPLACE INTO month VALUES (?,?,?,?,?,?,?)",
                params![
                    dish,
                    em.month,
                    watt_seconds,
                    samples,
                    down_bits,
                    up_bits,
                    serde_json::to_string(&totals).unwrap_or_default(),
                ],
            )?;
        }
        for (month, lat_totals) in lat_by_month {
            let existing: Option<(f64, f64, f64, f64, String)> = change
                .query_row(
                    "SELECT watt_seconds, samples, down_bits, up_bits, latency
                     FROM month WHERE dish = ? AND month = ?",
                    params![dish, month],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .optional()?;
            let (watt_seconds, samples, down_bits, up_bits, mut totals) = match existing {
                Some((ew, es, ed, eu, elat)) => (
                    ew,
                    es,
                    ed,
                    eu,
                    serde_json::from_str::<LatencyTotals>(&elat).unwrap_or_default(),
                ),
                None => (0.0, 0.0, 0.0, 0.0, LatencyTotals::default()),
            };
            totals.add(&lat_totals);
            change.execute(
                "INSERT OR REPLACE INTO month VALUES (?,?,?,?,?,?,?)",
                params![
                    dish,
                    month,
                    watt_seconds,
                    samples,
                    down_bits,
                    up_bits,
                    serde_json::to_string(&totals).unwrap_or_default(),
                ],
            )?;
        }
        change.execute(
            "DELETE FROM minute WHERE dish = ? AND minute < ?",
            params![dish, cutoff],
        )?;
        change.commit()
    }

    /// Archived monthly summaries older than the one-year minute window, oldest first.
    pub fn months(&self, dish: &str) -> Result<(Vec<MonthBucket>, Vec<LatencyMonthBucket>)> {
        let mut find = match self.0.prepare_cached(
            "SELECT month, watt_seconds, samples, down_bits, up_bits, latency
             FROM month WHERE dish = ? ORDER BY month ASC",
        ) {
            Ok(stmt) => stmt,
            Err(err) if is_no_such_table(&err) => return Ok((Vec::new(), Vec::new())),
            Err(err) => return Err(err),
        };
        let rows = find.query_map([dish], |row| {
            let month = row.get(0)?;
            let totals: LatencyTotals =
                serde_json::from_str(row.get_ref(5)?.as_str()?).unwrap_or_default();
            Ok((
                MonthBucket {
                    month,
                    watt_seconds: row.get(1)?,
                    samples: row.get(2)?,
                    downlink_bits: row.get(3)?,
                    uplink_bits: row.get(4)?,
                },
                LatencyMonthBucket { month, totals },
            ))
        })?;
        rows.collect()
    }

    /// Oldest first.
    pub fn events(&self, dish: &str) -> Result<Vec<OutageEvent>> {
        let mut find = match self
            .0
            .prepare_cached("SELECT detail FROM event WHERE dish = ? ORDER BY start_ms")
        {
            Ok(stmt) => stmt,
            Err(err) if is_no_such_table(&err) => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let rows = find.query_map([dish], |row| {
            Ok(serde_json::from_str(row.get_ref(0)?.as_str()?).ok())
        })?;
        rows.filter_map(Result::transpose).collect()
    }

    pub(crate) fn add_sky(&self, dish: &str, map: &Value) -> Result<()> {
        let now = crate::now_ms();
        let Some(sky) = SkySnapshot::of(map, now) else {
            return Ok(());
        };
        self.0.execute(
            "INSERT OR REPLACE INTO sky VALUES (?,?,?,?,?,?)",
            params![
                dish,
                now as i64,
                sky.size as i64,
                sky.max_theta,
                sky.frame,
                sky.cells
            ],
        )?;
        self.0.execute(
            "DELETE FROM sky WHERE dish = ? AND taken_ms < ?",
            params![dish, (now - SKY_KEPT_MS) as i64],
        )?;
        Ok(())
    }

    pub(crate) fn newest_sky_ms(&self, dish: &str) -> Result<Option<f64>> {
        let newest = "SELECT max(taken_ms) FROM sky WHERE dish = ?";
        let taken: Option<i64> = self.0.query_row(newest, [dish], |row| row.get(0))?;
        Ok(taken.map(|ms| ms as f64))
    }

    /// Oldest first.
    pub fn skies(&self, dish: &str) -> Result<Vec<SkySnapshot>> {
        let mut find = match self.0.prepare_cached(
            "SELECT taken_ms, size, max_theta, frame, cells
             FROM sky WHERE dish = ? ORDER BY taken_ms",
        ) {
            Ok(stmt) => stmt,
            Err(err) if is_no_such_table(&err) => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let rows = find.query_map([dish], |row| {
            Ok(SkySnapshot {
                taken_ms: row.get::<_, i64>(0)? as f64,
                size: usize::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
                max_theta: row.get(2)?,
                frame: row.get(3)?,
                cells: row.get(4)?,
            })
        })?;
        rows.collect()
    }

    pub(crate) fn note(&self, name: &str, value: &str) -> Result<()> {
        self.0
            .execute("INSERT OR REPLACE INTO note VALUES (?,?)", [name, value])
            .map(drop)
    }

    pub(crate) fn noted(&self, name: &str) -> Result<Option<String>> {
        match self
            .0
            .query_row("SELECT value FROM note WHERE name = ?", [name], |row| {
                row.get(0)
            })
            .optional()
        {
            Ok(val) => Ok(val),
            Err(err) if is_no_such_table(&err) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Notes that the user was told `key`. False when either process already did.
    pub fn claim_notice(&self, key: &str, now_ms: f64) -> Result<bool> {
        let added = self.0.execute(
            "INSERT OR IGNORE INTO notified (key, at_ms) VALUES (?, ?)",
            params![key, now_ms.round() as i64],
        )?;
        Ok(added > 0)
    }

    /// Lets `key` be told again. False when it was not noted.
    pub fn release_notice(&self, key: &str) -> Result<bool> {
        let gone = self
            .0
            .execute("DELETE FROM notified WHERE key = ?", [key])?;
        Ok(gone > 0)
    }

    /// What the user was told under `prefix`, without the prefix.
    pub fn notices(&self, prefix: &str) -> Result<Vec<String>> {
        let mut rows = self.0.prepare_cached(
            "SELECT substr(key, length(?1) + 1) FROM notified
             WHERE substr(key, 1, length(?1)) = ?1",
        )?;
        rows.query_map([prefix], |row| row.get(0))?.collect()
    }

    /// Drops old notes under `prefix`.
    pub fn forget_notices(&self, prefix: &str, before_ms: f64) -> Result<()> {
        self.0.execute(
            "DELETE FROM notified WHERE substr(key, 1, length(?1)) = ?1 AND at_ms < ?2",
            params![prefix, before_ms.round() as i64],
        )?;
        Ok(())
    }

    /// Notes where the dish points. Takes a status that was read anyway.
    pub fn note_aim(&self, dish: &str, status: &Value, now_ms: f64) -> Result<()> {
        let stats = &status["alignmentStats"];
        // While it is working out where it faces, or stowed, its aim is not one it was given.
        if stats["attitudeEstimationState"] != "FILTER_CONVERGED" || status["stowRequested"] == true
        {
            return Ok(());
        }
        let now = alignment(status);
        let aim = Aim {
            at_ms: now_ms,
            seen_ms: now_ms,
            azimuth_deg: now.azimuth_deg,
            elevation_deg: now.elevation_deg,
        };
        match self.aims(dish)?.last() {
            Some(last) if last.apart_deg(&aim) < MOVED_DEG => self.0.execute(
                "UPDATE aim SET seen_ms = max(seen_ms, ?) WHERE dish = ? AND at_ms = ?",
                params![now_ms as i64, dish, last.at_ms as i64],
            )?,
            _ => self.0.execute(
                "INSERT OR REPLACE INTO aim VALUES (?,?,?,?,?)",
                params![
                    dish,
                    now_ms as i64,
                    now_ms as i64,
                    aim.azimuth_deg,
                    aim.elevation_deg
                ],
            )?,
        };
        self.0.execute(
            "DELETE FROM aim WHERE dish = ? AND seen_ms < ?",
            params![dish, (now_ms - MINUTES_KEPT_MS) as i64],
        )?;
        Ok(())
    }

    /// Oldest first.
    pub fn aims(&self, dish: &str) -> Result<Vec<Aim>> {
        let mut find = match self.0.prepare_cached(
            "SELECT at_ms, seen_ms, azimuth, elevation FROM aim WHERE dish = ? ORDER BY at_ms",
        ) {
            Ok(stmt) => stmt,
            Err(err) if is_no_such_table(&err) => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let rows = find.query_map([dish], |row| {
            Ok(Aim {
                at_ms: row.get::<_, i64>(0)? as f64,
                seen_ms: row.get::<_, i64>(1)? as f64,
                azimuth_deg: row.get(2)?,
                elevation_deg: row.get(3)?,
            })
        })?;
        rows.collect()
    }

    /// A move the user told of, for one made before Uplook noted where the dish points.
    pub fn set_told_move(&self, dish: &str, from_ms: f64, to_ms: f64) -> Result<()> {
        let value = format!(
            "{} {} {}",
            from_ms as i64,
            to_ms as i64,
            crate::now_ms() as i64
        );
        self.note(&format!("{TOLD_MOVE}{dish}"), &value)
    }

    /// The move, and when the user told of it.
    pub fn told_move(&self, dish: &str) -> Result<Option<(Move, f64)>> {
        let told = self.noted(&format!("{TOLD_MOVE}{dish}"))?;
        Ok(told.and_then(|text| {
            let mut times = text.split(' ').map_while(|time| time.parse().ok());
            let (from_ms, to_ms, told_ms) = (times.next()?, times.next()?, times.next()?);
            Some((
                Move {
                    from_ms,
                    to_ms,
                    aims: None,
                },
                told_ms,
            ))
        }))
    }

    pub fn add_speed_test(&self, dish: &str, result: &SpeedTestResult) -> Result<()> {
        self.0.execute(
            "INSERT OR REPLACE INTO speed_test VALUES (?,?,?,?)",
            params![dish, result.at_ms as i64, result.down_mbps, result.up_mbps],
        )?;
        self.0.execute(
            "DELETE FROM speed_test WHERE dish = ? AND at_ms < ?",
            params![dish, (result.at_ms - EVENTS_KEPT_MS) as i64],
        )?;
        Ok(())
    }

    /// Oldest first.
    pub fn speed_tests(&self, dish: &str) -> Result<Vec<SpeedTestResult>> {
        let mut find = match self.0.prepare_cached(
            "SELECT at_ms, down_mbps, up_mbps FROM speed_test WHERE dish = ? ORDER BY at_ms",
        ) {
            Ok(stmt) => stmt,
            Err(err) if is_no_such_table(&err) => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let rows = find.query_map([dish], |row| {
            Ok(SpeedTestResult {
                at_ms: row.get::<_, i64>(0)? as f64,
                down_mbps: row.get(1)?,
                up_mbps: row.get(2)?,
            })
        })?;
        rows.collect()
    }

    /// Save five-minute speed rows for devices on a dish's router and prune rows older than 24h.
    pub fn add_client_speeds(
        &self,
        dish: &str,
        at_ms: f64,
        rows: &[(String, f64, f64)],
    ) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let tx = self.0.unchecked_transaction()?;
        {
            let mut stmt =
                tx.prepare_cached("INSERT OR REPLACE INTO client_speed VALUES (?,?,?,?,?)")?;
            for (client_key, down_mbps, up_mbps) in rows {
                if !down_mbps.is_finite()
                    || !up_mbps.is_finite()
                    || *down_mbps < 0.0
                    || *up_mbps < 0.0
                {
                    continue;
                }
                stmt.execute(params![dish, client_key, at_ms as i64, down_mbps, up_mbps])?;
            }
        }
        tx.execute(
            "DELETE FROM client_speed WHERE dish = ? AND at_ms < ?",
            params![dish, (at_ms - CLIENT_SPEED_KEPT_MS) as i64],
        )?;
        tx.commit()
    }

    /// Atomically commit per-device speed samples, daily deltas, and usage snapshot notes.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_client_usage(
        &self,
        dish: &str,
        at_ms: f64,
        speed_rows: &[(String, f64, f64)],
        daily: Option<ClientDailyBatch<'_>>,
        since_note_key: &str,
        totals_note_key: &str,
        totals_json: &str,
    ) -> Result<()> {
        let tx = rusqlite::Transaction::new_unchecked(
            &self.0,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        if !speed_rows.is_empty() {
            let mut stmt =
                tx.prepare_cached("INSERT OR REPLACE INTO client_speed VALUES (?,?,?,?,?)")?;
            for (client_key, down_mbps, up_mbps) in speed_rows {
                if !down_mbps.is_finite()
                    || !up_mbps.is_finite()
                    || *down_mbps < 0.0
                    || *up_mbps < 0.0
                {
                    continue;
                }
                stmt.execute(params![dish, client_key, at_ms as i64, down_mbps, up_mbps])?;
            }
            tx.execute(
                "DELETE FROM client_speed WHERE dish = ? AND at_ms < ?",
                params![dish, (at_ms - CLIENT_SPEED_KEPT_MS) as i64],
            )?;
        }
        if let Some(batch) = daily
            && !batch.deltas.is_empty()
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO client_daily (dish, client_key, day, rx_bytes, tx_bytes)
                 VALUES (?,?,?,?,?)
                 ON CONFLICT(dish, client_key, day) DO UPDATE SET
                     rx_bytes = rx_bytes + excluded.rx_bytes,
                     tx_bytes = tx_bytes + excluded.tx_bytes",
            )?;
            for (ck, rx, tx_bytes) in batch.deltas {
                if !rx.is_finite() || !tx_bytes.is_finite() || (*rx <= 0.0 && *tx_bytes <= 0.0) {
                    continue;
                }
                stmt.execute(params![dish, ck, batch.day, rx.max(0.0), tx_bytes.max(0.0)])?;
            }
            tx.execute(
                "DELETE FROM client_daily WHERE dish = ? AND day < ?",
                params![dish, batch.cutoff_day],
            )?;
        }
        let has_since: Option<String> = tx
            .query_row(
                "SELECT value FROM note WHERE name = ?",
                [since_note_key],
                |row| row.get(0),
            )
            .optional()?;
        if has_since.is_none() {
            tx.execute(
                "INSERT OR REPLACE INTO note VALUES (?,?)",
                params![since_note_key, at_ms.to_string()],
            )?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO note VALUES (?,?)",
            params![totals_note_key, totals_json],
        )?;
        tx.commit()
    }

    /// Five-minute speed history across one or more joined device keys, summing per timestamp.
    pub fn client_speeds(
        &self,
        dish: &str,
        keys: &[String],
        since_ms: i64,
    ) -> Result<Vec<ClientSpeedPoint>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let mut by_ts: std::collections::BTreeMap<i64, (f64, f64)> =
            std::collections::BTreeMap::new();
        let mut find = match self.0.prepare_cached(
            "SELECT at_ms, down_mbps, up_mbps FROM client_speed
             WHERE dish = ? AND client_key = ? AND at_ms >= ? ORDER BY at_ms",
        ) {
            Ok(stmt) => stmt,
            Err(err) if is_no_such_table(&err) => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        for key in keys {
            let rows = find.query_map(params![dish, key, since_ms], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, f64>(1)?,
                    row.get::<_, f64>(2)?,
                ))
            })?;
            for row in rows {
                let (at_ms, down_mbps, up_mbps) = row?;
                let entry = by_ts.entry(at_ms).or_insert((0.0, 0.0));
                entry.0 += down_mbps;
                entry.1 += up_mbps;
            }
        }
        Ok(by_ts
            .into_iter()
            .map(|(at_ms, (down_mbps, up_mbps))| ClientSpeedPoint {
                at_ms,
                down_mbps,
                up_mbps,
            })
            .collect())
    }

    /// Record a dish or router firmware version seen in a status reply already fetched.
    pub fn note_firmware(&self, dish: &str, kind: &str, version: &str, now_ms: f64) -> Result<()> {
        let version = version.trim();
        if version.is_empty() {
            return Ok(());
        }
        let now_i64 = now_ms as i64;
        let tx = rusqlite::Transaction::new_unchecked(
            &self.0,
            rusqlite::TransactionBehavior::Immediate,
        )?;
        let latest: Option<(i64, String)> = tx
            .query_row(
                "SELECT at_ms, version FROM firmware
                 WHERE dish = ? AND kind = ? ORDER BY at_ms DESC LIMIT 1",
                params![dish, kind],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match latest {
            Some((at_ms, prev)) if prev == version => {
                tx.execute(
                    "UPDATE firmware SET seen_ms = max(seen_ms, ?)
                     WHERE dish = ? AND kind = ? AND at_ms = ?",
                    params![now_i64, dish, kind, at_ms],
                )?;
            }
            _ => {
                tx.execute(
                    "INSERT OR REPLACE INTO firmware VALUES (?,?,?,?,?)",
                    params![dish, kind, now_i64, now_i64, version],
                )?;
            }
        }
        tx.execute(
            "DELETE FROM firmware WHERE dish = ? AND seen_ms < ?",
            params![dish, (now_ms - EVENTS_KEPT_MS) as i64],
        )?;
        tx.commit()
    }

    /// Insert a single aggregated minute bucket (used to populate demo history).
    #[allow(clippy::too_many_arguments)]
    pub fn add_history_minute(
        &self,
        dish: &str,
        minute_sec: i64,
        watt_seconds: f64,
        samples: f64,
        downlink_bits: Option<f64>,
        uplink_bits: Option<f64>,
        latency_json: &str,
    ) -> Result<()> {
        self.0.execute(
            "INSERT OR REPLACE INTO minute VALUES (?,?,?,?,?,?,?)",
            params![
                dish,
                minute_sec,
                watt_seconds,
                samples,
                downlink_bits,
                uplink_bits,
                latency_json
            ],
        )?;
        Ok(())
    }

    /// Insert a single outage/sleep event (used to populate demo history).
    pub fn add_history_event(&self, dish: &str, event: &OutageEvent) -> Result<()> {
        self.0.execute(
            "INSERT OR REPLACE INTO event VALUES (?,?,?,?,?)",
            params![
                dish,
                event.start_ms as i64,
                canonical_cause(&event.cause),
                event.duration_ms,
                serde_json::to_string(event).unwrap_or_default()
            ],
        )?;
        Ok(())
    }

    /// Insert a firmware timeline span at explicit timestamps (used to populate demo history).
    pub fn add_firmware_entry(
        &self,
        dish: &str,
        kind: &str,
        version: &str,
        at_ms: i64,
        seen_ms: i64,
    ) -> Result<()> {
        self.0.execute(
            "INSERT OR REPLACE INTO firmware VALUES (?,?,?,?,?)",
            params![dish, kind, at_ms, seen_ms, version],
        )?;
        Ok(())
    }

    /// Recorded firmware spans for a dish and its router, oldest first.
    pub fn firmware_history(&self, dish: &str) -> Result<Vec<FirmwareEntry>> {
        let mut find = match self.0.prepare_cached(
            "SELECT kind, at_ms, seen_ms, version FROM firmware
             WHERE dish = ? ORDER BY at_ms ASC",
        ) {
            Ok(stmt) => stmt,
            Err(err) if is_no_such_table(&err) => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let rows = find.query_map([dish], |row| {
            Ok(FirmwareEntry {
                kind: row.get(0)?,
                at_ms: row.get(1)?,
                seen_ms: row.get(2)?,
                version: row.get(3)?,
            })
        })?;
        let mut out: Vec<FirmwareEntry> = Vec::new();
        for row in rows {
            let entry = row?;
            if let Some(prev) = out.iter_mut().rev().find(|e| e.kind == entry.kind)
                && prev.version == entry.version
            {
                prev.seen_ms = prev.seen_ms.max(entry.seen_ms);
                continue;
            }
            out.push(entry);
        }
        Ok(out)
    }

    /// Accumulate positive per-device byte deltas for a local calendar day and prune rows older than `cutoff_day`.
    pub fn add_client_daily_deltas(
        &self,
        dish: &str,
        day: &str,
        cutoff_day: &str,
        deltas: &[(String, f64, f64)],
    ) -> Result<()> {
        if deltas.is_empty() {
            return Ok(());
        }
        let tx = self.0.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO client_daily (dish, client_key, day, rx_bytes, tx_bytes)
                 VALUES (?,?,?,?,?)
                 ON CONFLICT(dish, client_key, day) DO UPDATE SET
                     rx_bytes = rx_bytes + excluded.rx_bytes,
                     tx_bytes = tx_bytes + excluded.tx_bytes",
            )?;
            for (ck, rx, tx_bytes) in deltas {
                if !rx.is_finite() || !tx_bytes.is_finite() || (*rx <= 0.0 && *tx_bytes <= 0.0) {
                    continue;
                }
                stmt.execute(params![dish, ck, day, rx.max(0.0), tx_bytes.max(0.0)])?;
            }
        }
        tx.execute(
            "DELETE FROM client_daily WHERE dish = ? AND day < ?",
            params![dish, cutoff_day],
        )?;
        tx.commit()
    }

    /// Daily usage in GB summed across one or more joined device keys since `cutoff_day` (`YYYY-MM-DD`).
    pub fn client_daily_usage(
        &self,
        dish: &str,
        keys: &[String],
        cutoff_day: &str,
    ) -> Result<Vec<ClientDailyUsage>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let mut find = match self.0.prepare_cached(
            "SELECT day, rx_bytes, tx_bytes FROM client_daily
             WHERE dish = ? AND client_key = ? AND day >= ? ORDER BY day ASC",
        ) {
            Ok(stmt) => stmt,
            Err(err) if is_no_such_table(&err) => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let mut by_day: std::collections::BTreeMap<String, (f64, f64)> =
            std::collections::BTreeMap::new();
        for key in keys {
            let rows = find.query_map(params![dish, key, cutoff_day], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, f64>(1)?,
                    row.get::<_, f64>(2)?,
                ))
            })?;
            for row in rows {
                let (day, rx, tx) = row?;
                let e = by_day.entry(day).or_insert((0.0, 0.0));
                e.0 += rx;
                e.1 += tx;
            }
        }
        Ok(by_day
            .into_iter()
            .map(|(day, (rx, tx))| ClientDailyUsage {
                day,
                down_gb: rx / 1e9,
                up_gb: tx / 1e9,
            })
            .collect())
    }

    /// Append a rule action entry for a device and prune entries older than 30 days.
    pub fn add_rule_log(
        &self,
        dish: &str,
        client_key: &str,
        at_ms: f64,
        action: &str,
        detail: &str,
    ) -> Result<()> {
        let cutoff_ms = (at_ms - 30.0 * 86_400_000.0) as i64;
        self.0.execute(
            "INSERT OR REPLACE INTO rule_log (dish, client_key, at_ms, action, detail)
             VALUES (?,?,?,?,?)",
            params![dish, client_key, at_ms as i64, action, detail],
        )?;
        self.0.execute(
            "DELETE FROM rule_log WHERE dish = ? AND at_ms < ?",
            params![dish, cutoff_ms],
        )?;
        Ok(())
    }

    /// Recent rule log entries across one or more joined device keys, newest first.
    pub fn client_rule_log(
        &self,
        dish: &str,
        keys: &[String],
        limit: usize,
    ) -> Result<Vec<RuleLogEntry>> {
        if keys.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut find = match self.0.prepare_cached(
            "SELECT at_ms, action, detail FROM rule_log
             WHERE dish = ? AND client_key = ? ORDER BY at_ms DESC LIMIT ?",
        ) {
            Ok(stmt) => stmt,
            Err(err) if is_no_such_table(&err) => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let mut entries = Vec::new();
        for key in keys {
            let rows = find.query_map(params![dish, key, limit as i64], |row| {
                Ok(RuleLogEntry {
                    at_ms: row.get(0)?,
                    action: row.get(1)?,
                    detail: row.get(2)?,
                })
            })?;
            for row in rows {
                entries.push(row?);
            }
        }
        entries.sort_by_key(|a| std::cmp::Reverse(a.at_ms));
        entries.truncate(limit);
        Ok(entries)
    }
}

fn is_no_such_table(err: &rusqlite::Error) -> bool {
    err.to_string().contains("no such table")
}
