//! Per-dish device preferences and platform-appropriate host labels.
//! Storage and detection live in `uplook_recorder::host` so the app and recorder share them.

pub use uplook_recorder::host::{
    DevicePrefs, detect_host_identity, host_key_set, resolve_joined_key, set_fake_host_ip_override,
};

/// Platform-appropriate label for this computer ("This Mac" on macOS).
pub const HOST_SHORT_LABEL: &str = if cfg!(target_os = "macos") {
    "This Mac"
} else {
    "This PC"
};

pub const HOST_CLEAR_LABEL: &str = if cfg!(target_os = "macos") {
    "Clear Mac"
} else {
    "Clear PC"
};

pub const HOST_LONG_LABEL: &str = if cfg!(target_os = "macos") {
    "This Mac"
} else {
    "This computer"
};

pub const HOST_THIS_LOWER: &str = if cfg!(target_os = "macos") {
    "this Mac"
} else {
    "this computer"
};
