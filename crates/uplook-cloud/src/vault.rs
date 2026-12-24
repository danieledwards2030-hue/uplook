//! The login on disk: encrypted, with its key in the system's own keychain.

use crate::Session;
use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const SERVICE: &str = "uplook";
/// Where the key was before the app was renamed.
const FORMER_SERVICE: &str = "dishylink-rs";
const ENTRY: &str = "login key";
const NONCE_LENGTH: usize = 24;

#[derive(Clone)]
pub struct Vault {
    file: PathBuf,
    cipher: XChaCha20Poly1305,
}

fn file_in(folder: &Path) -> PathBuf {
    folder.join("login")
}

/// Whether a login is kept here. Does not touch the keychain, which may ask the user.
pub fn holds_login(folder: &Path) -> bool {
    file_in(folder).exists()
}

/// Waits for a refresh under way, which would otherwise put the login back.
pub fn forget(folder: &Path) {
    let _turn = turn(&file_in(folder));
    let _ = fs::remove_file(file_in(folder));
}

fn turn(login: &Path) -> std::io::Result<File> {
    let file = File::create(login.with_extension("lock"))?;
    file.lock()?;
    Ok(file)
}

impl Vault {
    /// May wait on the user, where the system asks before giving out the key.
    pub fn open(folder: &Path) -> Result<Self, String> {
        let why = |error: keyring::Error| format!("the system keychain is not available: {error}");
        let entry = keyring::Entry::new(SERVICE, ENTRY).map_err(why)?;
        let key = match entry.get_secret() {
            Ok(key) if key.len() == 32 => *Key::from_slice(&key),
            // Only a missing key is replaced. A refusal is not.
            Ok(_) | Err(keyring::Error::NoEntry) => {
                let former = keyring::Entry::new(FORMER_SERVICE, ENTRY).map_err(why)?;
                let key = match former.get_secret() {
                    Ok(key) if key.len() == 32 => *Key::from_slice(&key),
                    Ok(_) | Err(keyring::Error::NoEntry) => {
                        XChaCha20Poly1305::generate_key(&mut OsRng)
                    }
                    Err(error) => return Err(why(error)),
                };
                entry.set_secret(&key).map_err(why)?;
                let _ = former.delete_credential();
                key
            }
            Err(error) => return Err(why(error)),
        };
        Ok(Self {
            file: file_in(folder),
            cipher: XChaCha20Poly1305::new(&key),
        })
    }

    pub fn load(&self) -> Option<Session> {
        let bytes = fs::read(&self.file).ok()?;
        let (nonce, sealed) = bytes.split_at_checked(NONCE_LENGTH)?;
        let plain = self
            .cipher
            .decrypt(XNonce::from_slice(nonce), sealed)
            .ok()?;
        serde_json::from_slice(&plain).ok().map(Session::new)
    }

    pub fn save(&self, session: &Session) -> Result<(), String> {
        let plain = serde_json::to_vec(session.pairs()).map_err(|error| error.to_string())?;
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let sealed = self.cipher.encrypt(&nonce, &plain[..]);
        let sealed = sealed.map_err(|_| "the login could not be encrypted")?;
        let partial = self.file.with_extension("new");
        let write = || {
            let mut options = File::options();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let mut file = options.open(&partial)?;
            file.write_all(&nonce)?;
            file.write_all(&sealed)?;
            file.sync_all()?;
            fs::rename(&partial, &self.file)
        };
        write().map_err(|error: std::io::Error| error.to_string())
    }

    /// Since the login was last refreshed.
    pub(crate) fn age(&self) -> Option<Duration> {
        let written = fs::metadata(&self.file).ok()?.modified().ok()?;
        SystemTime::now().duration_since(written).ok()
    }

    /// Waits for any other process that is refreshing the login. Let go by dropping it.
    pub(crate) fn take_turn(&self) -> Result<File, String> {
        turn(&self.file).map_err(|error| format!("the saved login is not available: {error}"))
    }
}
