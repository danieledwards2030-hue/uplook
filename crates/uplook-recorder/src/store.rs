//! The history on disk. One process writes while others read.

use rusqlite::{Connection, OptionalExtension, Result, params};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;
use uplook_core::energy_buckets::MinuteBucket;
use uplook_core::latency_buckets::{LatencyMinuteBucket, LatencyTotals};
use uplook_core::telemetry::{OutageEvent, TelemetrySample, canonical_cause};

/// Seconds are kept for the charts' longest range, everything else for longer.
const SAMPLES_KEPT_MS: f64 = 6.0 * 3_600_000.0;
const SKY_KEPT_MS: f64 = 7.0 * 86_400_000.0;
const EVENTS_KEPT_MS: f64 = 366.0 * 86_400_000.0;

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
";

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
        (size > 0 && cells.len() == size * size).then(|| Self {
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
        let store = Connection::open(folder.join("history.db"))?;
        store.busy_timeout(Duration::from_secs(5))?;
        store.execute_batch(SCHEMA)?;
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
        let mut find = self.0.prepare_cached(
            "SELECT at_ms, latency_ms, drop_rate, down_bps, up_bps, power_w
             FROM sample WHERE dish = ? AND at_ms >= ? ORDER BY at_ms",
        )?;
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
        let mut find = self.0.prepare_cached(
            "SELECT minute, watt_seconds, samples, down_bits, up_bits, latency
             FROM minute WHERE dish = ? AND minute >= ? AND minute < ? ORDER BY minute",
        )?;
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

    /// Oldest first.
    pub fn events(&self, dish: &str) -> Result<Vec<OutageEvent>> {
        let mut find = self
            .0
            .prepare_cached("SELECT detail FROM event WHERE dish = ? ORDER BY start_ms")?;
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
                sky.size,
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
        let mut find = self.0.prepare_cached(
            "SELECT taken_ms, size, max_theta, frame, cells
             FROM sky WHERE dish = ? ORDER BY taken_ms",
        )?;
        let rows = find.query_map([dish], |row| {
            Ok(SkySnapshot {
                taken_ms: row.get::<_, i64>(0)? as f64,
                size: row.get(1)?,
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
        self.0
            .query_row("SELECT value FROM note WHERE name = ?", [name], |row| {
                row.get(0)
            })
            .optional()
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
}
