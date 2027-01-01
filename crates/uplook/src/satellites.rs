//! Satellites full view (opened from Home's Sky view — not a top-level tab).
//!
//! - Uses OMM/GP CSV from CelesTrak (supports 6-digit NORAD catalog numbers past 99999).
//! - Fetches at most once every 6 hours, ONLY while this view is open, cached on disk.
//! - Stops immediately on any non-200 HTTP response (zero retry loops) and uses the cached copy.
//! - Never sends the user's location or login to CelesTrak. Never runs in `uplook-recorder`.
//! - Computes SGP4 positions on a background thread and pauses immediately when hidden.
//! - Demo mode uses the bundled sample CSV (`assets/starlink-sample.csv`) and contacts nothing.
//! - Smoothly zooms between the Overhead dome (with obstruction map) and a 3D Globe
//!   whose map is bundled (`globe_map`), so no map service is contacted.

use crate::globe_map::{GlobeView, full_radius, outlined_text, unit};
use crate::location::DishLocation;
use crate::look::{
    SPACE_AMBER, SPACE_BG, SPACE_GOOD, SPACE_MUTED, SPACE_OUTLINE, SPACE_PRIMARY, amber, critical,
    good, muted, on_primary, outline, outlined_button, primary, surface, surface_alt, text,
    text_button,
};
use crate::satellite_icon::SatelliteIcon;
use chrono::{DateTime, NaiveDateTime, Utc};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Margin, Pos2, RichText, Sense, Stroke, vec2,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sgp4::{Classification, Constants, Elements};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use uplook_cloud::write_private_json;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

const CELESTRAK_URL: &str = "https://celestrak.org/NORAD/elements/gp.php?GROUP=starlink&FORMAT=csv";
const USER_AGENT: &str = concat!(
    "Uplook/",
    env!("CARGO_PKG_VERSION"),
    " (https://etherealpulse.net/uplook)"
);
const CACHE_CSV_FILE: &str = "satellites-starlink.csv";
const CACHE_META_FILE: &str = "satellites-meta.json";
/// Download at most once every 6 hours (CelesTrak updates ~every 2 hours).
const CACHE_TTL_MS: f64 = 6.0 * 3600.0 * 1000.0;
/// Wait at least 2 hours after a connection failure before asking CelesTrak again.
const CONN_FAIL_BACKOFF_MS: f64 = 2.0 * 3600.0 * 1000.0;
/// Wait at least 6 hours after a refusal / bad reply before asking CelesTrak again.
const REFUSAL_BACKOFF_MS: f64 = 6.0 * 3600.0 * 1000.0;
/// Minimum elevation angle (deg) where satellites are clearly in view of the dish.
const IN_VIEW_MIN_ELEVATION_DEG: f32 = 25.0;
/// Re-check cache age hourly while the Satellites view stays open.
const CACHE_RECHECK_EVERY: Duration = Duration::from_secs(3600);
/// Earth equatorial radius (km) & WGS84 flattening.
const WGS84_A_KM: f64 = 6378.137;
const WGS84_F: f64 = 1.0 / 298.257_223_563;
const WGS84_E2: f64 = WGS84_F * (2.0 - WGS84_F);
const EARTH_RADIUS_KM: f32 = 6371.0;
/// How fast the Earth turns, in radians a second.
const EARTH_TURN: f64 = 7.292_115e-5;
/// How far ahead a satellite's heading is taken.
const HEADING_SECONDS: f64 = 5.0;
/// How far the globe can be enlarged. Closer than this the bundled map looks coarse.
const MAX_ZOOM: f32 = 40.0;
const SAT_TINT: Color32 = Color32::from_rgb(236, 242, 255);

/// Bundled sample GP CSV for Demo mode (contacts nothing).
const DEMO_CSV: &str = include_str!("../../../assets/starlink-sample.csv");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum FailureKind {
    Connection,
    Refused,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CacheMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fetched_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_failure_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failure_kind: Option<FailureKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_error: Option<String>,
}

/// Shared single-slot mailbox holding only the newest snapshot so unread snapshots never pile up.
#[derive(Default)]
struct LatestSnapshot {
    slot: Mutex<Option<Arc<Snapshot>>>,
    worker_dead: Mutex<bool>,
}

#[derive(Debug, Clone)]
pub struct SatPoint {
    pub norad_id: u64,
    pub name: String,
    /// ECEF unit direction vector (X toward 0°E, Y toward 90°E, Z toward North Pole).
    pub ecef_unit: [f32; 3],
    pub alt_km: f32,
    pub speed_kms: f32,
    pub lat_deg: f32,
    pub lon_deg: f32,
    /// Topocentric coordinates relative to observer (valid when observer is known).
    pub distance_km: f32,
    pub azimuth_deg: f32,
    pub elevation_deg: f32,
    /// Where it will be a few seconds from now, relative to the Earth's radius.
    pub ahead: [f32; 3],
    /// The direction it will be in a few seconds from now: east, north, up.
    pub ahead_enu: [f32; 3],
    pub is_estimate: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub satellites: Vec<SatPoint>,
    pub total_count: usize,
    pub above_horizon: usize,
    pub in_view_count: usize,
    pub fetched_ms: Option<f64>,
    pub epoch_ms: Option<f64>,
    pub is_demo: bool,
    pub fetch_error: Option<String>,
}

enum WorkerCmd {
    SetActive(bool),
    SetObserver {
        loc: Option<(f64, f64)>,
        boresight: Option<(f64, f64)>,
    },
    LoadSource {
        demo: bool,
        cache_folder: Option<PathBuf>,
    },
    Stop,
}

struct PreparedSat {
    norad_id: u64,
    name: String,
    elements: Elements,
    constants: Constants,
}

struct LoadedCatalog {
    sats: Vec<PreparedSat>,
    fetched_ms: Option<f64>,
    epoch_ms: Option<f64>,
    is_demo: bool,
    fetch_error: Option<String>,
}

fn observer_ecef(lat_deg: f64, lon_deg: f64) -> [f64; 3] {
    let lat = lat_deg.to_radians();
    let lon = lon_deg.to_radians();
    let (slat, clat) = lat.sin_cos();
    let (slon, clon) = lon.sin_cos();
    let n = WGS84_A_KM / (1.0 - WGS84_E2 * slat * slat).sqrt();
    [
        n * clat * clon,
        n * clat * slon,
        n * (1.0 - WGS84_E2) * slat,
    ]
}

/// Greenwich Mean Sidereal Time (radians) for a UTC timestamp.
fn gmst_radians(now: DateTime<Utc>) -> f64 {
    let unix_s = now.timestamp() as f64 + now.timestamp_subsec_nanos() as f64 * 1e-9;
    let jd = unix_s / 86_400.0 + 2_440_587.5;
    let d = jd - 2_451_545.0;
    let gmst_deg = (280.460_618_37 + 360.985_647_366_29 * d).rem_euclid(360.0);
    gmst_deg.to_radians()
}

/// Parse CelesTrak OMM/GP CSV (supports 6-digit and larger `NORAD_CAT_ID`s).
fn parse_gp_csv(text: &str) -> Vec<PreparedSat> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let Some(header_line) = lines.next().map(|l| l.trim_start_matches('\u{FEFF}')) else {
        return Vec::new();
    };
    let cols: HashMap<&str, usize> = split_csv_line(header_line)
        .into_iter()
        .enumerate()
        .map(|(i, name)| (name.trim(), i))
        .collect();

    let need = |key: &str| cols.get(key).copied();
    let (
        Some(i_name),
        Some(i_id),
        Some(i_epoch),
        Some(i_mm),
        Some(i_ecc),
        Some(i_inc),
        Some(i_raan),
        Some(i_argp),
        Some(i_ma),
        Some(i_norad),
    ) = (
        need("OBJECT_NAME"),
        need("OBJECT_ID"),
        need("EPOCH"),
        need("MEAN_MOTION"),
        need("ECCENTRICITY"),
        need("INCLINATION"),
        need("RA_OF_ASC_NODE"),
        need("ARG_OF_PERICENTER"),
        need("MEAN_ANOMALY"),
        need("NORAD_CAT_ID"),
    )
    else {
        return Vec::new();
    };

    let i_bstar = need("BSTAR");
    let i_mmdot = need("MEAN_MOTION_DOT");
    let i_mmddot = need("MEAN_MOTION_DDOT");
    let i_elset = need("ELEMENT_SET_NO");
    let i_rev = need("REV_AT_EPOCH");
    let i_eph = need("EPHEMERIS_TYPE");
    let i_cls = need("CLASSIFICATION_TYPE");

    let mut out = Vec::new();
    for line in lines {
        let fields = split_csv_line(line);
        let get = |idx: usize| fields.get(idx).copied().map(str::trim);
        let Some(epoch_s) = get(i_epoch) else {
            continue;
        };
        let Some(datetime) = parse_epoch(epoch_s) else {
            continue;
        };
        let Some(norad_id) = get(i_norad).and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        let parse_f64 = |idx: usize| get(idx).and_then(|s| s.parse::<f64>().ok());
        let (
            Some(mean_motion),
            Some(eccentricity),
            Some(inclination),
            Some(right_ascension),
            Some(argument_of_perigee),
            Some(mean_anomaly),
        ) = (
            parse_f64(i_mm),
            parse_f64(i_ecc),
            parse_f64(i_inc),
            parse_f64(i_raan),
            parse_f64(i_argp),
            parse_f64(i_ma),
        )
        else {
            continue;
        };
        let classification = match i_cls.and_then(get) {
            Some("C") => Classification::Classified,
            Some("S") => Classification::Secret,
            _ => Classification::Unclassified,
        };
        let name = get(i_name)
            .filter(|s| !s.is_empty())
            .unwrap_or("STARLINK")
            .to_owned();
        let elements = Elements {
            object_name: Some(name.clone()),
            international_designator: get(i_id).map(str::to_owned),
            norad_id,
            classification,
            datetime,
            mean_motion_dot: i_mmdot.and_then(parse_f64).unwrap_or(0.0),
            mean_motion_ddot: i_mmddot.and_then(parse_f64).unwrap_or(0.0),
            drag_term: i_bstar.and_then(parse_f64).unwrap_or(0.0),
            element_set_number: i_elset
                .and_then(get)
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0),
            inclination,
            right_ascension,
            eccentricity,
            argument_of_perigee,
            mean_anomaly,
            mean_motion,
            revolution_number: i_rev
                .and_then(get)
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0),
            ephemeris_type: i_eph
                .and_then(get)
                .and_then(|s| s.parse::<u8>().ok())
                .unwrap_or(0),
        };
        let Ok(constants) = Constants::from_elements(&elements) else {
            continue;
        };
        out.push(PreparedSat {
            norad_id,
            name,
            elements,
            constants,
        });
    }
    out
}

fn split_csv_line(line: &str) -> Vec<&str> {
    let mut fields = Vec::new();
    let mut start = 0;
    let mut in_quotes = false;
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'"' => in_quotes = !in_quotes,
            b',' if !in_quotes => {
                fields.push(line[start..i].trim_matches('"'));
                start = i + 1;
            }
            _ => {}
        }
    }
    fields.push(line[start..].trim_matches('"'));
    fields
}

fn parse_epoch(s: &str) -> Option<NaiveDateTime> {
    let s = s.trim().trim_end_matches('Z');
    NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S"))
        .ok()
}

fn median_epoch_ms(sats: &[PreparedSat]) -> Option<f64> {
    if sats.is_empty() {
        return None;
    }
    let mut epochs: Vec<f64> = sats
        .iter()
        .map(|s| s.elements.datetime.and_utc().timestamp_millis() as f64)
        .collect();
    epochs.sort_by(f64::total_cmp);
    Some(epochs[epochs.len() / 2])
}

fn read_meta(folder: &Path) -> CacheMeta {
    fs::read_to_string(folder.join(CACHE_META_FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<CacheMeta>(&t).ok())
        .unwrap_or_default()
}

fn save_meta(folder: &Path, meta: &CacheMeta) {
    let _ = write_private_json(folder, CACHE_META_FILE, meta);
}

fn read_cache(folder: &Path) -> Option<(String, CacheMeta)> {
    let meta = read_meta(folder);
    let csv = fs::read_to_string(folder.join(CACHE_CSV_FILE)).ok()?;
    if csv.trim().is_empty() {
        return None;
    }
    Some((csv, meta))
}

fn save_cache(folder: &Path, csv: &str, fetched_ms: f64) {
    use std::io::Write;

    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let _ = fs::create_dir_all(folder);
    let target = folder.join(CACHE_CSV_FILE);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let partial = folder.join(format!("{CACHE_CSV_FILE}.{}.{seq}.tmp", std::process::id()));
    let write = || -> std::io::Result<()> {
        let mut options = fs::File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&partial)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
        file.write_all(csv.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&partial, &target)
    };
    if write().is_err() {
        let _ = fs::remove_file(&partial);
    }
    save_meta(
        folder,
        &CacheMeta {
            fetched_ms: Some(fetched_ms),
            last_failure_ms: None,
            failure_kind: None,
            last_error: None,
        },
    );
}

fn failure_backoff_ms(kind: FailureKind) -> f64 {
    match kind {
        FailureKind::Connection => CONN_FAIL_BACKOFF_MS,
        FailureKind::Refused => REFUSAL_BACKOFF_MS,
    }
}

fn fetch_celestrak_csv() -> Result<String, (FailureKind, String)> {
    // Use the operating system's native TLS stack (matching uplook-cloud/src/account.rs).
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(20)))
        .http_status_as_error(false)
        .build()
        .into();
    let mut resp = agent
        .get(CELESTRAK_URL)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "text/csv")
        .header("Accept-Encoding", "gzip")
        .call()
        .map_err(|err| {
            let msg = match err {
                ureq::Error::Timeout(_) => {
                    "CelesTrak couldn't be reached in time. Uplook will try again later."
                        .to_owned()
                }
                _ => "Couldn't connect to CelesTrak right now. Check your internet connection — Uplook will try again later.".to_owned(),
            };
            (FailureKind::Connection, msg)
        })?;
    let status = resp.status().as_u16();
    if status != 200 {
        // CelesTrak policy requires stopping immediately on any non-200 response.
        let msg = if status == 403 || status == 429 {
            format!(
                "CelesTrak isn't allowing downloads right now (HTTP {status}). Uplook stopped asking."
            )
        } else {
            format!(
                "CelesTrak couldn't send satellite data right now (HTTP {status}). Uplook stopped asking."
            )
        };
        return Err((FailureKind::Refused, msg));
    }
    let body = resp
        .body_mut()
        .with_config()
        .limit(32 * 1024 * 1024)
        .read_to_string()
        .map_err(|_| {
            (
                FailureKind::Connection,
                "Couldn't read CelesTrak's reply.".to_owned(),
            )
        })?;
    if !body.contains("NORAD_CAT_ID") {
        return Err((
            FailureKind::Refused,
            "CelesTrak's reply did not look like satellite data.".to_owned(),
        ));
    }
    Ok(body)
}

fn load_catalog(
    demo: bool,
    cache_folder: Option<&Path>,
    mem_failure: &mut Option<(f64, FailureKind, String)>,
) -> LoadedCatalog {
    let now_ms = Utc::now().timestamp_millis() as f64;
    if demo {
        let sats = parse_gp_csv(DEMO_CSV);
        let epoch_ms = median_epoch_ms(&sats);
        return LoadedCatalog {
            sats,
            fetched_ms: Some(now_ms),
            epoch_ms,
            is_demo: true,
            fetch_error: None,
        };
    }

    let disk_meta = cache_folder.map(read_meta).unwrap_or_default();
    let cached = cache_folder.and_then(read_cache);
    let cached_fetched_ms = cached.as_ref().and_then(|(_, m)| m.fetched_ms);

    let cache_fresh =
        cached_fetched_ms.is_some_and(|ts| (now_ms - ts) < CACHE_TTL_MS && (now_ms - ts) >= 0.0);

    if cache_fresh && let Some((csv, meta)) = cached {
        let sats = parse_gp_csv(&csv);
        let epoch_ms = median_epoch_ms(&sats);
        return LoadedCatalog {
            sats,
            fetched_ms: meta.fetched_ms,
            epoch_ms,
            is_demo: false,
            fetch_error: None,
        };
    }

    // Check persisted or in-memory failure backoff (2h after connection error, 6h after refusal).
    let disk_fail = disk_meta
        .last_failure_ms
        .zip(disk_meta.failure_kind)
        .map(|(ts, kind)| (ts, kind, disk_meta.last_error.clone()));
    let active_fail = disk_fail.or_else(|| {
        mem_failure
            .as_ref()
            .map(|(ts, kind, msg)| (*ts, *kind, Some(msg.clone())))
    });
    if let Some((fail_ms, kind, msg)) = active_fail {
        let wait_ms = failure_backoff_ms(kind);
        if (now_ms - fail_ms) < wait_ms && (now_ms - fail_ms) >= 0.0 {
            let base = msg.unwrap_or_else(|| {
                "CelesTrak was unavailable recently; Uplook is waiting before trying again."
                    .to_owned()
            });
            if let Some((csv, meta)) = cached {
                let note = format!("{base} Kept the saved copy.");
                let sats = parse_gp_csv(&csv);
                let epoch_ms = median_epoch_ms(&sats);
                return LoadedCatalog {
                    sats,
                    fetched_ms: meta.fetched_ms,
                    epoch_ms,
                    is_demo: false,
                    fetch_error: Some(note),
                };
            }
            return LoadedCatalog {
                sats: Vec::new(),
                fetched_ms: None,
                epoch_ms: None,
                is_demo: false,
                fetch_error: Some(base),
            };
        }
    }

    match fetch_celestrak_csv() {
        Ok(csv) => {
            *mem_failure = None;
            if let Some(dir) = cache_folder {
                save_cache(dir, &csv, now_ms);
            }
            let sats = parse_gp_csv(&csv);
            let epoch_ms = median_epoch_ms(&sats);
            LoadedCatalog {
                sats,
                fetched_ms: Some(now_ms),
                epoch_ms,
                is_demo: false,
                fetch_error: None,
            }
        }
        Err((kind, err)) => {
            *mem_failure = Some((now_ms, kind, err.clone()));
            if let Some(dir) = cache_folder {
                let mut meta = read_meta(dir);
                meta.last_failure_ms = Some(now_ms);
                meta.failure_kind = Some(kind);
                meta.last_error = Some(err.clone());
                save_meta(dir, &meta);
            }
            if let Some((csv, meta)) = cached {
                let note = format!("{err} Kept the saved copy.");
                let sats = parse_gp_csv(&csv);
                let epoch_ms = median_epoch_ms(&sats);
                return LoadedCatalog {
                    sats,
                    fetched_ms: meta.fetched_ms,
                    epoch_ms,
                    is_demo: false,
                    fetch_error: Some(note),
                };
            }
            LoadedCatalog {
                sats: Vec::new(),
                fetched_ms: None,
                epoch_ms: None,
                is_demo: false,
                fetch_error: Some(err),
            }
        }
    }
}

fn propagate_all(
    catalog: &LoadedCatalog,
    observer: Option<(f64, f64)>,
    boresight: Option<(f64, f64)>,
    now: DateTime<Utc>,
) -> Snapshot {
    let gmst = gmst_radians(now);
    let (s_g, c_g) = gmst.sin_cos();
    let naive_now = now.naive_utc();

    let obs_frame = observer.map(|(lat_deg, lon_deg)| {
        let (slat, clat) = lat_deg.to_radians().sin_cos();
        let (slon, clon) = lon_deg.to_radians().sin_cos();
        (observer_ecef(lat_deg, lon_deg), slat, clat, slon, clon)
    });

    let mut satellites = Vec::with_capacity(catalog.sats.len());
    let mut above_horizon = 0usize;
    let mut in_view_count = 0usize;
    let mut best_in_view: Option<(usize, f64)> = None;
    let mut best_horizon: Option<(usize, f64)> = None;

    for sat in &catalog.sats {
        let Ok(mins) = sat.elements.datetime_to_minutes_since_epoch(&naive_now) else {
            continue;
        };
        let Ok(pred) = sat.constants.propagate(mins) else {
            continue;
        };
        let [px, py, pz] = pred.position;
        let [vx, vy, vz] = pred.velocity;
        let speed_kms = (vx * vx + vy * vy + vz * vz).sqrt() as f32;

        // TEME -> ECEF rotation by -GMST
        let ex = c_g * px + s_g * py;
        let ey = -s_g * px + c_g * py;
        let ez = pz;
        let r = (ex * ex + ey * ey + ez * ez).sqrt();
        if !r.is_finite() || r < 6000.0 {
            continue;
        }
        let ecef_unit = [(ex / r) as f32, (ey / r) as f32, (ez / r) as f32];
        let lon_deg = ey.atan2(ex).to_degrees() as f32;
        let lat_deg = ez.atan2(ex.hypot(ey)).to_degrees() as f32;
        let alt_km = (r - WGS84_A_KM).max(0.0) as f32;

        // The same place a few seconds later, with the Earth turning beneath it.
        let ahead_km = [
            ex + (c_g * vx + s_g * vy + EARTH_TURN * ey) * HEADING_SECONDS,
            ey + (-s_g * vx + c_g * vy - EARTH_TURN * ex) * HEADING_SECONDS,
            ez + vz * HEADING_SECONDS,
        ];
        let ahead = ahead_km.map(|v| (v / r) as f32);

        let (distance_km, azimuth_deg, elevation_deg, ahead_enu) =
            if let Some(([ox, oy, oz], slat, clat, slon, clon)) = obs_frame {
                // East, north and up as seen from the dish, and the distance.
                let seen = |[x, y, z]: [f64; 3]| {
                    let (dx, dy, dz) = (x - ox, y - oy, z - oz);
                    let east = -slon * dx + clon * dy;
                    let north = -slat * clon * dx - slat * slon * dy + clat * dz;
                    let up = clat * clon * dx + clat * slon * dy + slat * dz;
                    let dist = (dx * dx + dy * dy + dz * dz).sqrt().max(1e-6);
                    ([east / dist, north / dist, up / dist], dist)
                };
                let ([east, north, up], dist) = seen([ex, ey, ez]);
                let az = east.atan2(north).to_degrees().rem_euclid(360.0);
                let el = up.clamp(-1.0, 1.0).asin().to_degrees();
                let next = seen(ahead_km).0.map(|v| v as f32);
                (dist as f32, az as f32, el as f32, next)
            } else {
                (0.0, 0.0, -90.0, [0.0; 3])
            };

        if observer.is_some() && elevation_deg >= 0.0 {
            above_horizon += 1;
            let idx = satellites.len();
            // Heuristic estimate only (Starlink doesn't report the real connected satellite).
            let score = if let Some((b_az, b_el)) = boresight {
                let b_az_r = b_az.to_radians();
                let b_el_r = b_el.to_radians();
                let s_az_r = (azimuth_deg as f64).to_radians();
                let s_el_r = (elevation_deg as f64).to_radians();
                let cos_ang = b_el_r.sin() * s_el_r.sin()
                    + b_el_r.cos() * s_el_r.cos() * (b_az_r - s_az_r).cos();
                cos_ang.clamp(-1.0, 1.0).acos() // smaller angle is better
            } else {
                (90.0 - elevation_deg as f64).abs() // highest elevation wins
            };
            if elevation_deg >= IN_VIEW_MIN_ELEVATION_DEG {
                in_view_count += 1;
                if best_in_view.is_none_or(|(_, best)| score < best) {
                    best_in_view = Some((idx, score));
                }
            }
            if best_horizon.is_none_or(|(_, best)| score < best) {
                best_horizon = Some((idx, score));
            }
        }

        satellites.push(SatPoint {
            norad_id: sat.norad_id,
            name: sat.name.clone(),
            ecef_unit,
            alt_km,
            speed_kms,
            lat_deg,
            lon_deg,
            distance_km,
            azimuth_deg,
            elevation_deg,
            ahead,
            ahead_enu,
            is_estimate: false,
        });
    }

    if let Some((idx, _)) = best_in_view.or(best_horizon) {
        satellites[idx].is_estimate = true;
    }

    Snapshot {
        total_count: satellites.len(),
        satellites,
        above_horizon,
        in_view_count,
        fetched_ms: catalog.fetched_ms,
        epoch_ms: catalog.epoch_ms,
        is_demo: catalog.is_demo,
        fetch_error: catalog.fetch_error.clone(),
    }
}

struct WorkerAliveGuard(Arc<LatestSnapshot>, Box<dyn Fn() + Send>);

impl Drop for WorkerAliveGuard {
    fn drop(&mut self) {
        if let Ok(mut dead) = self.0.worker_dead.lock() {
            *dead = true;
        }
        (self.1)();
    }
}

fn spawn_worker(
    rx: Receiver<WorkerCmd>,
    latest: Arc<LatestSnapshot>,
    wake: impl Fn() + Send + Clone + 'static,
) {
    thread::spawn(move || {
        let _guard = WorkerAliveGuard(latest.clone(), Box::new(wake.clone()));
        let mut active = false;
        let mut observer: Option<(f64, f64)> = None;
        let mut boresight: Option<(f64, f64)> = None;
        let mut catalog: Option<LoadedCatalog> = None;
        let mut mem_failure: Option<(f64, FailureKind, String)> = None;
        let mut last_tick = Instant::now() - Duration::from_secs(10);

        loop {
            let timeout = if active && catalog.is_some() {
                Duration::from_millis(250)
            } else {
                Duration::from_secs(2)
            };
            match rx.recv_timeout(timeout) {
                Ok(WorkerCmd::SetActive(on)) => {
                    active = on;
                    if active {
                        last_tick = Instant::now() - Duration::from_secs(10);
                    }
                }
                Ok(WorkerCmd::SetObserver { loc, boresight: bs }) => {
                    if loc != observer || bs != boresight {
                        observer = loc;
                        boresight = bs;
                        last_tick = Instant::now() - Duration::from_secs(10);
                    }
                }
                Ok(WorkerCmd::LoadSource { demo, cache_folder }) => {
                    let loaded = load_catalog(demo, cache_folder.as_deref(), &mut mem_failure);
                    catalog = Some(loaded);
                    last_tick = Instant::now() - Duration::from_secs(10);
                }
                Ok(WorkerCmd::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }

            if active
                && let Some(cat) = &catalog
                && last_tick.elapsed() >= Duration::from_secs(1)
            {
                let snap = propagate_all(cat, observer, boresight, Utc::now());
                // Overwrite any unread snapshot so memory stays bounded to a single snapshot.
                if let Ok(mut slot) = latest.slot.lock() {
                    *slot = Some(Arc::new(snap));
                }
                wake();
                last_tick = Instant::now();
            }
        }
    });
}

fn compass_dir(az_deg: f32) -> &'static str {
    const DIRS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
    let idx = (((az_deg + 22.5) / 45.0).floor() as i32).rem_euclid(8) as usize;
    DIRS[idx]
}

fn format_age(ms_ago: f64) -> String {
    let mins = (ms_ago.max(0.0) / 60_000.0).round();
    if mins < 1.0 {
        "just now".into()
    } else if mins < 60.0 {
        format!("{mins:.0} min ago")
    } else if mins < 48.0 * 60.0 {
        format!("{:.1} h ago", mins / 60.0)
    } else {
        format!("{:.1} days ago", mins / (60.0 * 24.0))
    }
}

/// Equal-power crossfade so the canvas is never blank halfway between Overhead and Globe.
fn crossfade_alphas(blend: f32) -> (f32, f32) {
    let t = ((blend - 0.15) / 0.70).clamp(0.0, 1.0);
    let angle = t * std::f32::consts::FRAC_PI_2;
    (angle.cos(), angle.sin())
}

/// Interactive Satellites view state.
pub struct SatellitesView {
    cmd_tx: Option<Sender<WorkerCmd>>,
    latest: Option<Arc<LatestSnapshot>>,
    snapshot: Option<Arc<Snapshot>>,
    active: bool,
    was_open: bool,
    loaded_source: Option<(bool, Option<PathBuf>)>,
    last_catalog_check: Option<Instant>,
    worker_error: Option<String>,
    initial_mode_chosen: bool,
    /// Smooth zoom blend: 0.0 = Overhead dome, 1.0 = Full 3D Globe.
    blend: f32,
    /// Target blend for smooth button transitions.
    blend_target: f32,
    dome_yaw: f32,
    dome_pitch: f32,
    globe_yaw: f32,
    globe_pitch: f32,
    /// 1.0 shows the whole globe.
    globe_zoom: f32,
    icon: SatelliteIcon,
    globe_initialized_for: Option<(i32, i32)>,
    selected_norad: Option<u64>,
    last_observer: Option<(f64, f64)>,
    last_boresight: Option<(f64, f64)>,
    loading: bool,
}

impl Default for SatellitesView {
    fn default() -> Self {
        Self {
            cmd_tx: None,
            latest: None,
            snapshot: None,
            active: false,
            was_open: false,
            loaded_source: None,
            last_catalog_check: None,
            worker_error: None,
            initial_mode_chosen: false,
            blend: 0.0,
            blend_target: 0.0,
            dome_yaw: 0.4,
            dome_pitch: 0.48,
            globe_yaw: -2.14,
            globe_pitch: 0.55,
            globe_zoom: 1.0,
            icon: SatelliteIcon::default(),
            globe_initialized_for: None,
            selected_norad: None,
            last_observer: None,
            last_boresight: None,
            loading: false,
        }
    }
}

impl Drop for SatellitesView {
    fn drop(&mut self) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(WorkerCmd::Stop);
        }
    }
}

pub enum SatellitesAction {
    None,
    OpenDishLocation,
}

pub struct SatellitesContext<'a> {
    pub dish_name: &'a str,
    pub location: Option<&'a DishLocation>,
    pub obstruction_map: Option<&'a Arc<Value>>,
    pub dish_status: &'a Value,
    pub demo_mode: bool,
    pub cache_folder: Option<PathBuf>,
}

impl SatellitesView {
    pub fn set_active(&mut self, active: bool) {
        if !active {
            self.was_open = false;
        }
        if self.active != active {
            self.active = active;
            if let Some(tx) = &self.cmd_tx {
                let _ = tx.send(WorkerCmd::SetActive(active));
            }
        }
    }

    fn ensure_worker(&mut self, ctx: &egui::Context) {
        if self.cmd_tx.is_some() {
            return;
        }
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let latest = Arc::new(LatestSnapshot::default());
        let wake_ctx = ctx.clone();
        spawn_worker(cmd_rx, latest.clone(), move || wake_ctx.request_repaint());
        self.cmd_tx = Some(cmd_tx);
        self.latest = Some(latest);
        self.worker_error = None;
        self.active = false;
    }

    pub fn show(&mut self, ui: &mut egui::Ui, ctx: &SatellitesContext<'_>) -> SatellitesAction {
        let SatellitesContext {
            dish_name,
            location,
            obstruction_map,
            dish_status,
            demo_mode,
            cache_folder,
        } = ctx;
        let dish_name = *dish_name;
        let location = *location;
        let obstruction_map = *obstruction_map;
        let dish_status = *dish_status;
        let demo_mode = *demo_mode;
        let cache_folder = cache_folder.clone();
        let mut out_action = SatellitesAction::None;
        let minimized = ui.ctx().input(|i| i.viewport().minimized == Some(true));
        let just_opened = !minimized && !self.was_open;
        self.was_open = !minimized;
        self.ensure_worker(ui.ctx());
        self.set_active(!minimized);

        // Take newest snapshot from single-slot mailbox and detect if the worker stopped.
        if let Some(latest) = &self.latest {
            if let Ok(mut slot) = latest.slot.lock()
                && let Some(snap) = slot.take()
            {
                self.snapshot = Some(snap);
                self.loading = false;
                self.worker_error = None;
            }
            if latest.worker_dead.lock().is_ok_and(|d| *d) {
                self.loading = false;
                self.worker_error = Some(if self.snapshot.is_some() {
                    "Satellite updates stopped unexpectedly. Showing the last saved positions."
                        .to_owned()
                } else {
                    "Couldn't load satellite positions right now. Try reopening Satellites."
                        .to_owned()
                });
            }
        }

        // Check catalog age whenever the view opens, when source changes, or hourly while open.
        // `load_catalog` still enforces the 6-hour download TTL and persisted 2h/6h failure backoff.
        let source_key = (demo_mode, if demo_mode { None } else { cache_folder });
        let source_changed = self.loaded_source.as_ref() != Some(&source_key);
        let hourly_due = self
            .last_catalog_check
            .is_some_and(|t| t.elapsed() >= CACHE_RECHECK_EVERY);
        if !minimized && (source_changed || just_opened || hourly_due) {
            self.loaded_source = Some(source_key.clone());
            self.last_catalog_check = Some(Instant::now());
            if self.snapshot.is_none() && self.worker_error.is_none() {
                self.loading = true;
            }
            if let Some(tx) = &self.cmd_tx {
                let _ = tx.send(WorkerCmd::LoadSource {
                    demo: source_key.0,
                    cache_folder: source_key.1,
                });
            }
        }

        let obs = location.map(|l| (l.lat, l.lon));
        let boresight = match (
            uplook_cloud::number(&dish_status["boresightAzimuthDeg"]),
            uplook_cloud::number(&dish_status["boresightElevationDeg"]),
        ) {
            (Some(az), Some(el)) if el > 0.0 && el <= 90.0 => Some((az, el)),
            _ => None,
        };
        if obs != self.last_observer || boresight != self.last_boresight {
            self.last_observer = obs;
            self.last_boresight = boresight;
            if let Some(tx) = &self.cmd_tx {
                let _ = tx.send(WorkerCmd::SetObserver {
                    loc: obs,
                    boresight,
                });
            }
        }

        // Center globe on the dish the first time we learn its coordinates.
        if let Some((lat, lon)) = obs {
            let bucket = ((lat.round() as i32), (lon.round() as i32));
            if self.globe_initialized_for != Some(bucket) {
                self.globe_initialized_for = Some(bucket);
                self.center_globe(lat, lon);
            }
            self.initial_mode_chosen = true;
        } else if !self.initial_mode_chosen && self.snapshot.is_some() {
            // Default to Globe ONCE on first open with no location; never override clicking Overhead.
            self.initial_mode_chosen = true;
            self.blend = 1.0;
            self.blend_target = 1.0;
        }

        // Smooth transition toward target blend (Overhead <-> Globe).
        if (self.blend - self.blend_target).abs() > 0.004 {
            let dt = ui.input(|i| i.stable_dt).clamp(0.008, 0.05);
            let step = (dt * 4.5).min(1.0);
            self.blend += (self.blend_target - self.blend) * step;
            ui.ctx().request_repaint();
        } else {
            self.blend = self.blend_target;
        }

        // Header toolbar: title, mode toggle buttons, age note.
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(
                RichText::new(format!("Satellites · {dish_name}"))
                    .size(18.0)
                    .strong()
                    .color(text()),
            );
            ui.add_space(6.0);
            let overhead_active = self.blend_target < 0.5;
            if view_toggle_pill(ui, "Overhead", overhead_active).clicked() {
                self.blend_target = 0.0;
            }
            if view_toggle_pill(ui, "Globe", !overhead_active).clicked() {
                self.blend_target = 1.0;
                self.globe_zoom = 1.0;
            }
            if let Some(snap) = &self.snapshot {
                ui.add_space(8.0);
                let count_text = if location.is_some() && self.blend < 0.5 {
                    format!(
                        "{} in view of your dish ({} above horizon)",
                        snap.in_view_count, snap.above_horizon
                    )
                } else {
                    format!("{} satellites", snap.total_count)
                };
                ui.label(RichText::new(count_text).color(muted()).size(12.5));
            }
        });

        // Data age and status banner (CelesTrak refusal / demo note / worker stopped).
        if let Some(snap) = &self.snapshot {
            let now_ms = Utc::now().timestamp_millis() as f64;
            let mut meta_parts = Vec::new();
            if snap.is_demo {
                meta_parts.push("Demo sample (no network requests)".to_owned());
            } else if let Some(fetched) = snap.fetched_ms {
                meta_parts.push(format!("Downloaded {}", format_age(now_ms - fetched)));
            }
            if let Some(epoch) = snap.epoch_ms {
                meta_parts.push(format!("Orbit data {}", format_age(now_ms - epoch)));
            }
            if let Some(loc) = location {
                meta_parts.push(loc.source_note());
            }
            ui.label(
                RichText::new(meta_parts.join("  ·  "))
                    .color(muted())
                    .size(11.5),
            );

            if let Some(err) = self.worker_error.as_deref().or(snap.fetch_error.as_deref()) {
                ui.add_space(4.0);
                egui::Frame::new()
                    .fill(amber().gamma_multiply(0.12))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.label(RichText::new(err).color(amber()).size(12.0));
                    });
            }
        } else if let Some(err) = &self.worker_error {
            ui.add_space(4.0);
            egui::Frame::new()
                .fill(amber().gamma_multiply(0.12))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.label(RichText::new(err).color(amber()).size(12.0));
                });
        } else if self.loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new("Loading Starlink orbit data…")
                        .color(muted())
                        .size(12.5),
                );
            });
        }

        if location.is_none() && self.blend_target < 0.5 {
            ui.add_space(4.0);
            egui::Frame::new()
                .fill(surface_alt())
                .stroke(Stroke::new(1.0, outline().gamma_multiply(0.45)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("No dish location yet — Overhead needs an approximate location. You can still view the Globe.")
                                .color(text())
                                .size(12.0),
                        );
                        if outlined_button(ui, "Set location on Dish").clicked() {
                            out_action = SatellitesAction::OpenDishLocation;
                        }
                    });
                });
        }

        ui.add_space(8.0);

        // Main interactive canvas + optional side detail card.
        let total_w = ui.available_width();
        let show_side = self.selected_norad.is_some() && total_w >= 760.0;
        let canvas_h = (ui.available_height() - 36.0).max(260.0);
        let canvas_w = if show_side { total_w - 260.0 } else { total_w };

        let selected_sat = self.selected_norad.and_then(|id| {
            self.snapshot
                .as_ref()?
                .satellites
                .iter()
                .find(|s| s.norad_id == id)
                .cloned()
        });

        let mut close_selected = false;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            let (rect, response) = ui
                .allocate_exact_size(vec2(canvas_w.max(240.0), canvas_h), Sense::click_and_drag());

            // Scrolling out of Overhead leads to the globe, and from there it zooms the map.
            if let Some(pointer) = response.hover_pos() {
                let (scroll, pinch) = ui.input(|i| (i.smooth_scroll_delta().y, i.zoom_delta()));
                if self.blend_target >= 1.0 {
                    let factor = (scroll * 0.004).exp() * pinch;
                    if (factor - 1.0).abs() > 1e-4 {
                        self.zoom_globe(rect, pointer, factor);
                    }
                } else {
                    let delta = -scroll * 0.0025 + (1.0 - pinch);
                    if delta.abs() > 2.5e-4 {
                        self.blend_target = (self.blend_target + delta).clamp(0.0, 1.0);
                        self.blend = self.blend_target;
                    }
                }
            }

            let drag = response.drag_delta();
            if self.blend < 0.5 {
                self.dome_yaw -= drag.x * 0.006;
                self.dome_pitch = (self.dome_pitch + drag.y * 0.006).clamp(0.25, 1.52);
            } else {
                self.turn_globe(-drag / (full_radius(rect) * self.globe_zoom));
            }

            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 14.0, SPACE_BG);

            let (overhead_alpha, globe_alpha) = crossfade_alphas(self.blend);
            let snapshot = self.snapshot.clone();
            let mut overhead_hits: Vec<(u64, Pos2, f32)> = Vec::new();
            let mut globe_hits: Vec<(u64, Pos2, f32)> = Vec::new();

            if globe_alpha > 0.01 {
                self.draw_globe(
                    &painter,
                    rect,
                    location,
                    snapshot.as_deref(),
                    globe_alpha,
                    &mut globe_hits,
                );
            }
            if overhead_alpha > 0.01 {
                self.draw_overhead(
                    &painter,
                    rect,
                    obstruction_map,
                    dish_status,
                    location.is_some(),
                    snapshot.as_deref(),
                    overhead_alpha,
                    &mut overhead_hits,
                );
            }

            let hit_targets = if overhead_alpha >= globe_alpha {
                &overhead_hits
            } else {
                &globe_hits
            };

            if response.clicked()
                && let Some(click_pos) = response.interact_pointer_pos()
            {
                let picked = hit_targets
                    .iter()
                    .filter_map(|&(id, pos, r)| {
                        let d = pos.distance(click_pos);
                        (d <= r + 8.0).then_some((id, d))
                    })
                    .min_by(|a, b| a.1.total_cmp(&b.1))
                    .map(|(id, _)| id);
                self.selected_norad = picked;
            }

            if show_side && let Some(sat) = &selected_sat {
                ui.allocate_ui(vec2(248.0, canvas_h), |ui| {
                    if render_sat_detail(ui, sat, location.is_some()) {
                        close_selected = true;
                    }
                });
            }
        });

        if !show_side && let Some(sat) = &selected_sat {
            ui.add_space(6.0);
            if render_sat_detail(ui, sat, location.is_some()) {
                close_selected = true;
            }
        }
        if close_selected {
            self.selected_norad = None;
        }

        // Bottom control bar with zoom slider and Estimate legend.
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            let globe = self.blend_target >= 0.5;
            if globe {
                ui.label(RichText::new("Zoom").color(muted()).size(11.5));
                ui.add(
                    egui::Slider::new(&mut self.globe_zoom, 1.0..=MAX_ZOOM)
                        .logarithmic(true)
                        .show_value(false),
                );
                if let Some((lat, lon)) = obs
                    && text_button(ui, "Center on dish").clicked()
                {
                    self.center_globe(lat, lon);
                }
            }
            if location.is_some() {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    crate::look::dot(ui, good());
                    ui.label(
                        RichText::new("Likely connected (estimate)")
                            .color(muted())
                            .size(11.5),
                    );
                });
            }
            ui.label(
                RichText::new(if globe {
                    "Drag to rotate · Scroll to zoom · Click a satellite"
                } else {
                    "Drag to rotate · Scroll out for the globe · Click a satellite"
                })
                .color(muted())
                .size(11.5),
            );
        });

        out_action
    }

    fn center_globe(&mut self, lat: f64, lon: f64) {
        self.globe_yaw = lon.to_radians() as f32;
        // Seen a little from the side, so the line up to the satellite shows.
        let tilt = -0.4 * (lat.signum() as f32) / self.globe_zoom;
        self.globe_pitch = (lat.to_radians() as f32 + tilt).clamp(-1.45, 1.45);
    }

    /// Turn the globe by a distance on its surface, in Earth radii.
    fn turn_globe(&mut self, by: egui::Vec2) {
        self.globe_yaw += by.x / self.globe_pitch.cos().max(0.25);
        self.globe_pitch = (self.globe_pitch - by.y).clamp(-1.45, 1.45);
    }

    /// Zoom, keeping what is under the pointer in place.
    fn zoom_globe(&mut self, rect: egui::Rect, pointer: Pos2, factor: f32) {
        let before = self.globe_zoom;
        self.globe_zoom = (before * factor).clamp(1.0, MAX_ZOOM);
        let offset = (pointer - rect.center()) / full_radius(rect);
        if offset.length() < before * 0.8 {
            self.turn_globe(offset * (1.0 / before - 1.0 / self.globe_zoom));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_overhead(
        &mut self,
        painter: &egui::Painter,
        rect: egui::Rect,
        obstruction_map: Option<&Arc<Value>>,
        dish_status: &Value,
        has_location: bool,
        snapshot: Option<&Snapshot>,
        alpha: f32,
        hit_targets: &mut Vec<(u64, Pos2, f32)>,
    ) {
        let radius = rect.width().min(rect.height()) * 0.42;
        let center = rect.center() + vec2(0.0, radius * 0.14);
        let project_enu = |east: f32, north: f32, up: f32| -> Option<(Pos2, f32)> {
            let (sy, cy) = self.dome_yaw.sin_cos();
            let (sp, cp) = self.dome_pitch.sin_cos();
            // Rotate around vertical axis (yaw)
            let x1 = east * cy - (-north) * sy;
            let z1 = east * sy + (-north) * cy;
            let y1 = up;
            // Tilt camera above the horizon by `dome_pitch`.
            let y2 = y1 * cp - z1 * sp;
            let z2 = y1 * sp + z1 * cp;
            let depth = z2 + 3.2;
            if depth <= 0.2 {
                return None;
            }
            let scale = 2.6 / depth;
            Some((
                Pos2::new(
                    center.x + x1 * radius * scale,
                    center.y - y2 * radius * scale,
                ),
                scale,
            ))
        };

        // Elevation rings (horizon, 30°, 60°).
        for el_deg in [0.0_f32, 30.0, 60.0] {
            let el = el_deg.to_radians();
            let r = el.cos();
            let y = el.sin();
            let mut pts = Vec::with_capacity(73);
            for i in 0..=72 {
                let a = (i as f32 / 72.0) * std::f32::consts::TAU;
                if let Some((p, _)) = project_enu(a.sin() * r, a.cos() * r, y) {
                    pts.push(p);
                }
            }
            let ring_alpha = if el_deg == 0.0 { 0.55 } else { 0.25 } * alpha;
            if pts.len() >= 2 {
                painter.line(
                    pts,
                    Stroke::new(1.0, SPACE_OUTLINE.gamma_multiply(ring_alpha)),
                );
            }
        }

        // Obstruction map dome overlay from existing Sky data.
        if let Some(map) = obstruction_map
            && let Some(cells) = map["snr"].as_array()
        {
            let size = usize::try_from(map["numRows"].as_u64().unwrap_or(0)).unwrap_or(0);
            if size > 1 && size.checked_mul(size) == Some(cells.len()) {
                let max_theta = (map["maxThetaDeg"].as_f64().unwrap_or(80.0) as f32).to_radians();
                let dish_framed = match map["mapReferenceFrame"].as_str() {
                    Some("FRAME_UT") => true,
                    Some("FRAME_EARTH") => false,
                    _ => uplook_core::alignment::is_mini(dish_status),
                };
                let az_deg = dish_status["boresightAzimuthDeg"].as_f64().unwrap_or(0.0) as f32;
                let (sin, cos) = az_deg.to_radians().sin_cos();
                let centre_idx = (size - 1) as f32 / 2.0;
                let step = (size / 42).max(1);
                for row in (0..size).step_by(step) {
                    for col in (0..size).step_by(step) {
                        let cell = &cells[row * size + col];
                        let usable = cell.as_f64().unwrap_or(-1.0);
                        if usable < 0.0 {
                            continue;
                        }
                        let right = (col as f32 - centre_idx) / centre_idx;
                        let up_grid = (centre_idx - row as f32) / centre_idx;
                        let (east, north) = if dish_framed {
                            (right * cos - up_grid * sin, -right * sin - up_grid * cos)
                        } else {
                            (right, up_grid)
                        };
                        let radial = east.hypot(north);
                        if radial > 1.0 {
                            continue;
                        }
                        let zenith = radial * max_theta;
                        let spread = if radial == 0.0 {
                            0.0
                        } else {
                            zenith.sin() / radial
                        };
                        let lost = 1.0 - usable;
                        let col_rgb = if lost <= 0.005 {
                            Color32::from_rgba_unmultiplied(232, 234, 237, (28.0 * alpha) as u8)
                        } else if lost <= 0.25 {
                            SPACE_AMBER.gamma_multiply(0.32 * alpha)
                        } else {
                            critical().gamma_multiply(0.42 * alpha)
                        };
                        if let Some((p, _)) =
                            project_enu(east * spread, north * spread, zenith.cos())
                        {
                            painter.circle_filled(p, 2.0, col_rgb);
                        }
                    }
                }
            }
        }

        // Compass labels around the horizon.
        for (i, label) in ["N", "E", "S", "W"].into_iter().enumerate() {
            let a = i as f32 * std::f32::consts::FRAC_PI_2;
            if let Some((p, _)) = project_enu(a.sin() * 1.14, a.cos() * 1.14, 0.0) {
                let c = if i == 0 { SPACE_PRIMARY } else { SPACE_MUTED }.gamma_multiply(alpha);
                painter.text(
                    p,
                    Align2::CENTER_CENTER,
                    label,
                    FontId::proportional(12.0),
                    c,
                );
            }
        }

        // Starlink satellites above the horizon, and the dish under the middle of the dome.
        let mut batch = self.icon.batch(painter.ctx());
        let mut link = None;
        for sat in snapshot.iter().flat_map(|s| &s.satellites) {
            if sat.elevation_deg < 0.0 {
                continue;
            }
            let az = sat.azimuth_deg.to_radians();
            let el = sat.elevation_deg.to_radians();
            let r = el.cos();
            let Some((p, _)) = project_enu(az.sin() * r, az.cos() * r, el.sin()) else {
                continue;
            };
            let [e, n, u] = sat.ahead_enu;
            let heading = project_enu(e, n, u).map_or(vec2(0.0, -1.0), |(q, _)| q - p);
            let is_sel = self.selected_norad == Some(sat.norad_id);
            let in_view = sat.elevation_deg >= IN_VIEW_MIN_ELEVATION_DEG;
            let (width, strength) = match () {
                () if sat.is_estimate => (38.0, 1.0),
                () if is_sel => (34.0, 1.0),
                () if in_view => (30.0, 0.95),
                () => (16.0, 0.3),
            };
            if is_sel {
                let ring = Stroke::new(1.5, SPACE_PRIMARY.gamma_multiply(0.8 * alpha));
                painter.circle_stroke(p, width * 0.62, ring);
            }
            if sat.is_estimate {
                link = Some((p, heading, width));
            } else {
                batch.add(p, width, heading, SAT_TINT.gamma_multiply(strength * alpha));
            }
            hit_targets.push((sat.norad_id, p, width * 0.4));
        }
        batch.draw(painter);
        let dish = project_enu(0.0, 0.0, 0.0).map(|(p, _)| p);
        if let (Some(dish), Some(link)) = (dish, link) {
            self.draw_link(painter, Some(dish), link, alpha);
        }
        if let Some(dish) = dish
            && has_location
        {
            draw_dish(painter, dish, alpha);
            let at = dish + vec2(0.0, 12.0);
            outlined_text(
                painter,
                at,
                Align2::CENTER_TOP,
                "Your dish",
                11.5,
                SPACE_AMBER,
                alpha,
            );
        }
    }

    /// The likely connected satellite and a line to it. Dashed, because it is a guess.
    fn draw_link(
        &mut self,
        painter: &egui::Painter,
        dish: Option<Pos2>,
        (sat, heading, width): (Pos2, egui::Vec2, f32),
        alpha: f32,
    ) {
        if let Some(dish) = dish {
            let glow = Stroke::new(6.0, SPACE_GOOD.gamma_multiply(0.16 * alpha));
            painter.line_segment([dish, sat], glow);
            let line = Stroke::new(2.0, SPACE_GOOD.gamma_multiply(alpha));
            painter.extend(egui::Shape::dashed_line(&[dish, sat], line, 7.0, 4.0));
        }
        painter.circle_filled(sat, width * 0.62, SPACE_GOOD.gamma_multiply(0.14 * alpha));
        painter.circle_stroke(
            sat,
            width * 0.62,
            Stroke::new(1.5, SPACE_GOOD.gamma_multiply(0.8 * alpha)),
        );
        let mut batch = self.icon.batch(painter.ctx());
        batch.add(sat, width, heading, Color32::WHITE.gamma_multiply(alpha));
        batch.draw(painter);
        outlined_text(
            painter,
            sat - vec2(0.0, width * 0.62 + 3.0),
            Align2::CENTER_BOTTOM,
            "Likely connected (estimate)",
            11.5,
            SPACE_GOOD,
            alpha,
        );
    }

    fn draw_globe(
        &mut self,
        painter: &egui::Painter,
        rect: egui::Rect,
        location: Option<&DishLocation>,
        snapshot: Option<&Snapshot>,
        alpha: f32,
        hit_targets: &mut Vec<(u64, Pos2, f32)>,
    ) {
        let view = GlobeView::new(
            rect,
            self.globe_yaw,
            self.globe_pitch,
            self.globe_zoom,
            alpha,
        );
        view.draw_ground(painter);

        // Heights are exaggerated on the whole globe, and less so the closer the view is.
        let lift = (1.0 + 1.5 / view.zoom) / EARTH_RADIUS_KM;
        let fit = (full_radius(rect) / 190.0).clamp(0.55, 1.3);
        let width = (7.0 * fit * view.zoom.powf(0.45)).min(30.0);
        let strength = (0.62 + 0.1 * (view.zoom - 1.0)).min(0.95);
        let mut batch = self.icon.batch(painter.ctx());
        let mut link = None;
        for sat in snapshot.iter().flat_map(|s| &s.satellites) {
            let height = 1.0 + (sat.alt_km * lift).clamp(0.03, 0.45);
            let (pos, depth) = view.project(sat.ecef_unit.map(|v| v * height));
            let behind = depth < 0.0 && pos.distance(view.center) < view.radius;
            if behind || !rect.expand(width).contains(pos) {
                continue;
            }
            let heading = view.project(sat.ahead.map(|v| v * height)).0 - pos;
            let is_sel = self.selected_norad == Some(sat.norad_id);
            if sat.is_estimate && depth >= 0.0 {
                link = Some((pos, heading, (width * 1.6).max(22.0)));
            } else if is_sel {
                let wide = (width * 1.5).max(20.0);
                let ring = Stroke::new(1.5, SPACE_PRIMARY.gamma_multiply(0.8 * alpha));
                painter.circle_stroke(pos, wide * 0.62, ring);
                batch.add(pos, wide, heading, Color32::WHITE.gamma_multiply(alpha));
            } else {
                let dim = if depth >= 0.0 { strength } else { 0.35 };
                batch.add(pos, width, heading, SAT_TINT.gamma_multiply(dim * alpha));
            }
            if depth >= -0.2 {
                hit_targets.push((sat.norad_id, pos, width * 0.4));
            }
        }
        batch.draw(painter);

        let mut taken = Vec::new();
        let dish = location
            .map(|loc| view.project(unit(loc.lat, loc.lon)))
            .filter(|(_, depth)| *depth >= 0.0);
        if let Some(link) = link {
            self.draw_link(painter, dish.map(|(p, _)| p), link, alpha);
            let (sat, _, wide) = link;
            let label = sat - vec2(0.0, wide * 0.62 + 10.0);
            taken.push(egui::Rect::from_center_size(label, vec2(160.0, 18.0)));
            taken.push(egui::Rect::from_center_size(sat, vec2(wide, wide) * 1.3));
        }
        if let Some((pos, _)) = dish {
            draw_dish(painter, pos, alpha);
            let at = pos + vec2(0.0, 12.0);
            let below = Align2::CENTER_TOP;
            taken.push(outlined_text(
                painter,
                at,
                below,
                "Dish (approx.)",
                11.5,
                SPACE_AMBER,
                alpha,
            ));
        }
        view.draw_names(painter, &mut taken);
    }
}

fn draw_dish(painter: &egui::Painter, at: Pos2, alpha: f32) {
    let ring = Stroke::new(1.5, SPACE_AMBER.gamma_multiply(0.8 * alpha));
    painter.circle_stroke(at, 8.0, ring);
    painter.circle_filled(at, 3.6, SPACE_AMBER.gamma_multiply(alpha));
}

fn view_toggle_pill(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let (fill, text_color, stroke) = if active {
        (primary(), on_primary(), Stroke::NONE)
    } else {
        (
            surface_alt(),
            text(),
            Stroke::new(1.0, outline().gamma_multiply(0.6)),
        )
    };
    ui.add(
        egui::Button::new(RichText::new(label).size(12.0).strong().color(text_color))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(99)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn render_sat_detail(ui: &mut egui::Ui, sat: &SatPoint, has_observer: bool) -> bool {
    let mut close = false;
    egui::Frame::new()
        .fill(surface())
        .stroke(Stroke::new(1.0, outline().gamma_multiply(0.55)))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&sat.name).strong().color(text()).size(13.5));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if text_button(ui, "Close").clicked() {
                            close = true;
                        }
                    });
                });
                ui.label(
                    RichText::new(format!("Catalog #{}", sat.norad_id))
                        .color(muted())
                        .size(11.5),
                );
                if sat.is_estimate {
                    ui.add_space(6.0);
                    egui::Frame::new()
                        .fill(good().gamma_multiply(0.14))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(8, 5))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new("Estimate — likely connected. Starlink doesn't report the real satellite.")
                                    .color(good())
                                    .size(11.5),
                            );
                        });
                }
                ui.add_space(10.0);
                crate::look::fact(ui, "Height", &format!("{:.0} km", sat.alt_km), text());
                crate::look::fact(ui, "Speed", &format!("{:.2} km/s", sat.speed_kms), text());
                if has_observer {
                    crate::look::fact(
                        ui,
                        "Direction",
                        &if sat.elevation_deg >= 0.0 {
                            format!(
                                "{} ({:.0}° · {:.0}° up)",
                                compass_dir(sat.azimuth_deg),
                                sat.azimuth_deg,
                                sat.elevation_deg
                            )
                        } else {
                            "Below the horizon".to_owned()
                        },
                        text(),
                    );
                    crate::look::fact(
                        ui,
                        "Distance",
                        &format!("{:.0} km", sat.distance_km),
                        text(),
                    );
                } else {
                    crate::look::fact(
                        ui,
                        "Over Earth",
                        &format!("{:.1}°, {:.1}°", sat.lat_deg, sat.lon_deg),
                        text(),
                    );
                }
            });
        });
    close
}
