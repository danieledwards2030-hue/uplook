//! What the MCP server and the sign-in tool share: the login's encryption.

use dishy_cloud::Session;

/// The classic age key, though the crate now prefers its post-quantum one: that key is
/// too long to paste, and a login ends long before it could be broken.
#[allow(deprecated)]
mod keys {
    pub type Key = age::x25519::Identity;
    pub type PublicKey = age::x25519::Recipient;

    pub fn new_key() -> Key {
        Key::generate()
    }
}
pub use keys::{Key, PublicKey, new_key};

/// Lock a login so that only the holder of the matching key can read it.
pub fn seal(session: &Session, to: &PublicKey) -> Result<Vec<u8>, String> {
    age::encrypt(to, &session.to_secret_bytes()).map_err(|error| error.to_string())
}

pub fn open(sealed: &[u8], key: &Key) -> Result<Session, String> {
    let bytes = age::decrypt(key, sealed)
        .map_err(|_| "that login was not made for this server's key, or is damaged")?;
    Session::from_secret_bytes(&bytes).ok_or_else(|| "that file does not hold a login".into())
}
