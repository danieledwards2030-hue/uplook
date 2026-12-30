//! The user's own starlink.com account: its session, its telemetry, and requests it
//! relays to their equipment. An observed interface, not a published one.

mod account;
pub mod router_write;
mod session;
pub mod signin;
pub mod vault;

pub use account::{
    Account, CloudError, Device, DeviceKind, MAX_DEVICE_NAME_CHARS, Read, ServiceLine,
    SnowMeltMode, UPDATE_WINDOW_HOURS, bypassed_router, main_router, number,
    router_config_is_complete,
};
pub use router_write::{
    DeviceWriteOutcome, DeviceWriteRequest, EMPTY_OK_FILE, LIST_UNREADABLE, LOCK_FILE,
    LOCK_TIMEOUT, LockError, MESH_LIST_UNREADABLE, RouterWriteGuard, SAVED_CONFIGS_FILE,
    SAVED_MESH_CONFIGS_FILE, SavedMeshConfigs, SavedRouterConfigs, Settled, WriteHooks,
    acquire_router_lock, entry_has_settings, execute_device_write, find_missing_configs,
    find_missing_mesh_nodes, is_permanently_blocked, lock_path, rest_of_config_present, set_aside,
    try_acquire_router_lock, write_private_json,
};
pub use session::Session;
pub use vault::Vault;
