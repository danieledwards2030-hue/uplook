//! The user's own starlink.com account: its session, its telemetry, and requests it
//! relays to their equipment. An observed interface, not a published one.

mod account;
mod session;
pub mod signin;
pub mod vault;

pub use account::{
    Account, CloudError, Device, DeviceKind, Read, ServiceLine, main_router, number,
};
pub use session::Session;
pub use vault::Vault;
