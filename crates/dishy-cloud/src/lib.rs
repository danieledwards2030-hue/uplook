//! The user's own starlink.com account: its session, its telemetry, and requests it
//! relays to their equipment. An observed interface, not a published one.

mod account;
mod session;
pub mod signin;

pub use account::{Account, CloudError, Device, DeviceKind, Read};
pub use session::Session;
