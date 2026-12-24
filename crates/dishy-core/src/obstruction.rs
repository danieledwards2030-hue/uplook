//! The dish's obstruction grid, summed up by compass direction.

use serde::Serialize;
use serde_json::Value;

/// Lost fractions that separate clear from partial, and partial from obstructed.
pub const CLEAR_UP_TO: f64 = 0.005;
pub const PARTIAL_UP_TO: f64 = 0.25;

const COMPASS: [&str; 8] = [
    "north",
    "north-east",
    "east",
    "south-east",
    "south",
    "south-west",
    "west",
    "north-west",
];

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Sector {
    pub direction: &'static str,
    pub cells_seen: usize,
    pub cells_partly_blocked: usize,
    pub cells_blocked: usize,
    /// The highest the obstruction reaches, in degrees above the horizon.
    pub blocked_up_to_elevation_deg: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Survey {
    pub percent_of_sky_mapped: f64,
    pub sectors: Vec<Sector>,
}

/// `None` when the grid is missing or not square. `is_mini` decides which way up a
/// grid is when the dish does not say.
pub fn survey(map: &Value, boresight_azimuth_deg: f64, is_mini: bool) -> Option<Survey> {
    let size = usize::try_from(map["numRows"].as_u64()?).ok()?;
    let cells = map["snr"]
        .as_array()
        .filter(|cells| size > 1 && cells.len() == size * size)?;
    let max_theta = map["maxThetaDeg"].as_f64().unwrap_or(80.0);
    let dish_framed = match map["mapReferenceFrame"].as_str() {
        Some("FRAME_UT") => true,
        Some("FRAME_EARTH") => false,
        _ => is_mini,
    };
    let (sin, cos) = boresight_azimuth_deg.to_radians().sin_cos();
    let centre = (size - 1) as f64 / 2.0;
    let mut sectors = COMPASS.map(|direction| Sector {
        direction,
        ..Sector::default()
    });
    let (mut sky, mut seen) = (0_usize, 0_usize);
    for (index, cell) in cells.iter().enumerate() {
        let right = ((index % size) as f64 - centre) / centre;
        let up = (centre - (index / size) as f64) / centre;
        // A dish-framed grid has the boresight at the bottom. Turn it to north.
        let (east, north) = if dish_framed {
            (right * cos - up * sin, -right * sin - up * cos)
        } else {
            (right, up)
        };
        // Before any turning, whose rounding would move cells across the rim.
        let radial = right.hypot(up);
        if radial > 1.0 {
            continue;
        }
        sky += 1;
        let usable = cell.as_f64().unwrap_or(-1.0);
        if usable < 0.0 {
            continue;
        }
        seen += 1;
        let bearing = east.atan2(north).to_degrees().rem_euclid(360.0);
        let sector = &mut sectors[(bearing / 45.0).round() as usize % 8];
        sector.cells_seen += 1;
        let lost = 1.0 - usable;
        if lost <= CLEAR_UP_TO {
            continue;
        }
        if lost <= PARTIAL_UP_TO {
            sector.cells_partly_blocked += 1;
        } else {
            sector.cells_blocked += 1;
            let elevation = 90.0 - radial * max_theta;
            let highest = sector.blocked_up_to_elevation_deg.get_or_insert(elevation);
            *highest = highest.max(elevation);
        }
    }
    let percent_of_sky_mapped = 100.0 * seen as f64 / sky.max(1) as f64;
    Some(Survey {
        percent_of_sky_mapped,
        sectors: sectors.into(),
    })
}
