//! Is the dish pointing where it should? SpaceX's own rule, as the original ported
//! it from the dish's web app: within 5° of a target that is a band of elevations.

use serde::Serialize;
use serde_json::Value;

const LIMIT_DEG: f64 = 5.0;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Alignment {
    /// The dish has worked out which way it is facing.
    pub is_valid: bool,
    pub is_aligned: bool,
    pub azimuth_deg: f64,
    pub elevation_deg: f64,
    pub desired_azimuth_deg: f64,
    /// `None` when the dish reported no target.
    pub desired_elevation_deg: Option<f64>,
    pub lowest_good_elevation_deg: f64,
    pub highest_good_elevation_deg: f64,
    /// The angle between where it points and its exact target.
    pub pointing_error_deg: f64,
    /// Current less target, the short way round.
    pub azimuth_error_deg: f64,
    pub tilt_deg: f64,
}

pub fn separation_deg(az_a: f64, el_a: f64, az_b: f64, el_b: f64) -> f64 {
    let (el_a, el_b) = (el_a.to_radians(), el_b.to_radians());
    let cos = el_a.sin() * el_b.sin() + el_a.cos() * el_b.cos() * (az_a - az_b).to_radians().cos();
    cos.clamp(-1.0, 1.0).acos().to_degrees()
}

fn wrap(angle: f64) -> f64 {
    let wrapped = angle.rem_euclid(360.0);
    if wrapped < 180.0 {
        wrapped
    } else {
        wrapped - 360.0
    }
}

/// Kits that normally lie flat may aim right up to the zenith.
fn lies_flat(status: &Value) -> bool {
    let hardware = status["deviceInfo"]["hardwareVersion"]
        .as_str()
        .unwrap_or("")
        .to_lowercase();
    let hardware = hardware.strip_prefix("rev_").unwrap_or(&hardware);
    let motorised = status["hasActuators"] == "HAS_ACTUATORS_YES";
    hardware.contains("aviation")
        || hardware.starts_with("rev4_hp")
        || (hardware.starts_with("hp") && !motorised)
}

pub fn is_mini(status: &Value) -> bool {
    let hardware = status["deviceInfo"]["hardwareVersion"]
        .as_str()
        .unwrap_or("")
        .to_lowercase();
    hardware
        .strip_prefix("rev_")
        .unwrap_or(&hardware)
        .starts_with("mini")
}

pub fn alignment(status: &Value) -> Alignment {
    let stats = &status["alignmentStats"];
    let number = |value: &Value| value.as_f64().unwrap_or(0.0);
    let state = stats["attitudeEstimationState"].as_str();
    let is_valid = matches!(state, Some("FILTER_CONVERGED" | "FILTER_UNCONVERGED"));
    let azimuth = number(&status["boresightAzimuthDeg"]);
    let elevation = number(&status["boresightElevationDeg"]);
    let desired_azimuth = number(&stats["desiredBoresightAzimuthDeg"]);
    let desired = stats["desiredBoresightElevationDeg"]
        .as_f64()
        .filter(|deg| *deg != 0.0);

    let highest = if status["mobilityClass"] == "MOBILE" || lies_flat(status) {
        90.0
    } else {
        75.0
    };
    let lowest = desired.map_or(70.0, |deg| deg.min(70.0));
    let band = lowest >= 50.0;
    let off = wrap(desired_azimuth - azimuth);
    let near =
        |target: f64| separation_deg(desired_azimuth, target, azimuth, elevation) < LIMIT_DEG;
    // The azimuth error as it looks on the sky, which shrinks towards the zenith.
    let (cos_off, el) = (off.to_radians().cos(), elevation.to_radians());
    let on_sky = (cos_off.powi(2) * el.cos().powi(2) + el.sin().powi(2))
        .sqrt()
        .acos()
        .to_degrees();
    let inside =
        elevation > lowest && elevation < highest && off.abs() < 90.0 && on_sky < LIMIT_DEG;

    Alignment {
        is_valid,
        is_aligned: is_valid && (near(lowest) || (band && (near(highest) || inside))),
        azimuth_deg: azimuth,
        elevation_deg: elevation,
        desired_azimuth_deg: desired_azimuth,
        desired_elevation_deg: desired,
        lowest_good_elevation_deg: (lowest - LIMIT_DEG).clamp(0.0, 90.0),
        highest_good_elevation_deg: (if band { highest } else { lowest } + LIMIT_DEG)
            .clamp(0.0, 90.0),
        pointing_error_deg: separation_deg(
            azimuth,
            elevation,
            desired_azimuth,
            desired.unwrap_or(elevation),
        ),
        azimuth_error_deg: wrap(azimuth - desired_azimuth),
        tilt_deg: number(&stats["tiltAngleDeg"]),
    }
}
