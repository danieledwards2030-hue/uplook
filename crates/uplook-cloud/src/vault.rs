//! The login at rest:
//! - Standard builds (`file-vault`): encrypted on disk with XChaCha20-Poly1305, key in the system keychain.
//! - Mac App Store builds (`app-store` on macOS): stored directly in Apple's Data Protection Keychain
//!   (using only Apple's encryption) in the shared access group `<TEAM_ID>.net.etherealpulse.uplook`,
//!   readable after first unlock so the background recorder works while the screen is locked.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[cfg(all(feature = "app-store", feature = "file-vault"))]
compile_error!("features `app-store` and `file-vault` cannot be enabled together");

#[cfg(all(feature = "app-store", not(target_os = "macos")))]
compile_error!("The `app-store` feature is supported on macOS only.");

#[cfg(not(any(feature = "app-store", feature = "file-vault")))]
compile_error!("enable either `file-vault` or `app-store`");

const UNREADABLE: &str = "the saved login could not be read";

fn lock_file_in(folder: &Path) -> PathBuf {
    folder.join("login.lock")
}

fn turn(folder: &Path) -> std::io::Result<File> {
    // Not truncated: Windows can refuse that while another process holds the lock.
    let mut options = File::options();
    options.write(true).create(true).truncate(false);
    let file = options.open(lock_file_in(folder))?;
    file.lock()?;
    Ok(file)
}

use crate::session::wipe_bytes;
#[cfg(all(target_os = "macos", feature = "app-store"))]
use crate::session::wipe_string;

#[cfg(all(target_os = "macos", feature = "app-store"))]
mod mac_dp_vault {
    use super::{UNREADABLE, turn};
    use crate::Session;
    use serde::{Deserialize, Serialize};
    use std::ffi::c_void;
    use std::fs::File;
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    const SERVICE: &str = "net.etherealpulse.uplook.login";
    const ACCOUNT: &str = "session";
    const GROUP_SUFFIX: &str = "net.etherealpulse.uplook";

    type OSStatus = i32;
    type CFIndex = isize;
    type CFTypeRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFDataRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFBooleanRef = *const c_void;
    type CFStringEncoding = u32;

    const K_CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;
    const ERR_SEC_SUCCESS: OSStatus = 0;
    const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
    const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFAllocatorDefault: CFAllocatorRef;
        static kCFBooleanTrue: CFBooleanRef;
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;

        fn CFRelease(cf: CFTypeRef);
        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: CFStringEncoding,
            is_external_representation: u8,
        ) -> CFStringRef;
        fn CFStringGetLength(the_string: CFStringRef) -> CFIndex;
        fn CFStringGetMaximumSizeForEncoding(
            length: CFIndex,
            encoding: CFStringEncoding,
        ) -> CFIndex;
        fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut u8,
            buffer_size: CFIndex,
            encoding: CFStringEncoding,
        ) -> u8;
        fn CFDataCreate(alloc: CFAllocatorRef, bytes: *const u8, length: CFIndex) -> CFDataRef;
        fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
        fn CFDataGetLength(the_data: CFDataRef) -> CFIndex;
        fn CFGetTypeID(cf: CFTypeRef) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
        fn CFDictionaryCreate(
            allocator: CFAllocatorRef,
            keys: *const CFTypeRef,
            values: *const CFTypeRef,
            num_values: CFIndex,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFDictionaryRef;
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecClass: CFStringRef;
        static kSecClassGenericPassword: CFStringRef;
        static kSecAttrService: CFStringRef;
        static kSecAttrAccount: CFStringRef;
        static kSecAttrComment: CFStringRef;
        static kSecAttrAccessGroup: CFStringRef;
        static kSecAttrAccessible: CFStringRef;
        static kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly: CFStringRef;
        static kSecUseDataProtectionKeychain: CFStringRef;
        static kSecValueData: CFStringRef;
        static kSecReturnData: CFStringRef;
        static kSecReturnAttributes: CFStringRef;
        static kSecMatchLimit: CFStringRef;
        static kSecMatchLimitOne: CFStringRef;

        fn SecItemAdd(attributes: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemUpdate(query: CFDictionaryRef, attributes_to_update: CFDictionaryRef)
        -> OSStatus;
        fn SecItemCopyMatching(query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemDelete(query: CFDictionaryRef) -> OSStatus;
        fn SecCopyErrorMessageString(status: OSStatus, reserved: *mut c_void) -> CFStringRef;
    }

    struct CfOwned(CFTypeRef);
    impl Drop for CfOwned {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn cf_str(s: &str) -> Result<CfOwned, String> {
        let p = unsafe {
            CFStringCreateWithBytes(
                kCFAllocatorDefault,
                s.as_ptr(),
                s.len() as CFIndex,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        };
        if p.is_null() {
            Err("could not create keychain string".into())
        } else {
            Ok(CfOwned(p))
        }
    }

    fn cf_data(bytes: &[u8]) -> Result<CfOwned, String> {
        let p =
            unsafe { CFDataCreate(kCFAllocatorDefault, bytes.as_ptr(), bytes.len() as CFIndex) };
        if p.is_null() {
            Err("could not create keychain data".into())
        } else {
            Ok(CfOwned(p))
        }
    }

    fn cf_dict(pairs: &[(CFTypeRef, CFTypeRef)]) -> Result<CfOwned, String> {
        let keys: Vec<CFTypeRef> = pairs.iter().map(|(k, _)| *k).collect();
        let vals: Vec<CFTypeRef> = pairs.iter().map(|(_, v)| *v).collect();
        let p = unsafe {
            CFDictionaryCreate(
                kCFAllocatorDefault,
                keys.as_ptr(),
                vals.as_ptr(),
                pairs.len() as CFIndex,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
        };
        if p.is_null() {
            Err("could not create keychain query".into())
        } else {
            Ok(CfOwned(p))
        }
    }

    fn status_err(status: OSStatus) -> String {
        let desc = unsafe {
            let s = SecCopyErrorMessageString(status, ptr::null_mut());
            if s.is_null() {
                None
            } else {
                let owned = CfOwned(s);
                let len = CFStringGetLength(owned.0);
                let max = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
                let mut buf = vec![0u8; max as usize];
                if CFStringGetCString(owned.0, buf.as_mut_ptr(), max, K_CF_STRING_ENCODING_UTF8)
                    != 0
                {
                    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                    Some(String::from_utf8_lossy(&buf[..end]).into_owned())
                } else {
                    None
                }
            }
        };
        match desc {
            Some(d) => format!("the macOS keychain returned error {status}: {d}"),
            None => format!("the macOS keychain returned error {status}"),
        }
    }

    fn access_group() -> Result<String, String> {
        use objc2_foundation::{NSBundle, NSString};
        let info = NSBundle::mainBundle()
            .infoDictionary()
            .ok_or("missing app Info.plist")?;
        let key = NSString::from_str("UplookTeamID");
        let obj = info
            .objectForKey(&key)
            .ok_or("missing UplookTeamID in Info.plist")?;
        let team = obj
            .downcast::<NSString>()
            .map_err(|_| "invalid UplookTeamID in Info.plist")?
            .to_string();
        let trimmed = team.trim();
        if trimmed.is_empty() || trimmed.starts_with("__") {
            return Err("UplookTeamID is not set in Info.plist".into());
        }
        Ok(format!("{trimmed}.{GROUP_SUFFIX}"))
    }

    #[derive(Serialize, Deserialize)]
    struct StoredLogin {
        saved_at_ms: u64,
        pairs: Vec<(String, String)>,
    }

    impl Drop for StoredLogin {
        fn drop(&mut self) {
            for (name, value) in &mut self.pairs {
                super::wipe_string(name);
                super::wipe_string(value);
            }
        }
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    }

    #[derive(Clone)]
    pub struct Vault {
        folder: PathBuf,
        access_group: String,
    }

    pub fn holds_login(_folder: &Path) -> bool {
        let Ok(group) = access_group() else {
            return false;
        };
        let (Ok(group), Ok(service), Ok(account)) =
            (cf_str(&group), cf_str(SERVICE), cf_str(ACCOUNT))
        else {
            return false;
        };
        let Ok(query) = (unsafe {
            cf_dict(&[
                (kSecClass, kSecClassGenericPassword),
                (kSecUseDataProtectionKeychain, kCFBooleanTrue),
                (kSecAttrAccessGroup, group.0),
                (kSecAttrService, service.0),
                (kSecAttrAccount, account.0),
                (kSecReturnAttributes, kCFBooleanTrue),
                (kSecMatchLimit, kSecMatchLimitOne),
            ])
        }) else {
            return false;
        };
        let mut out: CFTypeRef = ptr::null();
        let status = unsafe { SecItemCopyMatching(query.0, &raw mut out) };
        if !out.is_null() {
            let _ = CfOwned(out);
        }
        // Any other answer is not "no login": it may be locked, or refused for now.
        status != ERR_SEC_ITEM_NOT_FOUND
    }

    pub fn forget(folder: &Path) {
        let _turn = turn(folder);
        let Ok(group) = access_group() else {
            return;
        };
        if let (Ok(group), Ok(service), Ok(account)) =
            (cf_str(&group), cf_str(SERVICE), cf_str(ACCOUNT))
            && let Ok(query) = (unsafe {
                cf_dict(&[
                    (kSecClass, kSecClassGenericPassword),
                    (kSecUseDataProtectionKeychain, kCFBooleanTrue),
                    (kSecAttrAccessGroup, group.0),
                    (kSecAttrService, service.0),
                    (kSecAttrAccount, account.0),
                ])
            })
        {
            let _ = unsafe { SecItemDelete(query.0) };
        }
    }

    impl Vault {
        pub fn open(folder: &Path) -> Result<Self, String> {
            Ok(Self {
                folder: folder.to_path_buf(),
                access_group: access_group()?,
            })
        }

        fn load_raw(&self) -> Result<Option<StoredLogin>, String> {
            let group = cf_str(&self.access_group)?;
            let service = cf_str(SERVICE)?;
            let account = cf_str(ACCOUNT)?;
            let query = unsafe {
                cf_dict(&[
                    (kSecClass, kSecClassGenericPassword),
                    (kSecUseDataProtectionKeychain, kCFBooleanTrue),
                    (kSecAttrAccessGroup, group.0),
                    (kSecAttrService, service.0),
                    (kSecAttrAccount, account.0),
                    (kSecReturnData, kCFBooleanTrue),
                    (kSecMatchLimit, kSecMatchLimitOne),
                ])?
            };
            let mut out: CFTypeRef = ptr::null();
            let status = unsafe { SecItemCopyMatching(query.0, &raw mut out) };
            if status == ERR_SEC_ITEM_NOT_FOUND {
                return Ok(None);
            }
            if status != ERR_SEC_SUCCESS {
                return Err(status_err(status));
            }
            if out.is_null() {
                return Err("the saved login is empty".into());
            }
            let owned = CfOwned(out);
            let bytes = unsafe {
                let len = CFDataGetLength(owned.0);
                let p = CFDataGetBytePtr(owned.0);
                if p.is_null() || len < 0 {
                    return Err("the saved login is empty".into());
                }
                std::slice::from_raw_parts(p, len as usize)
            };
            serde_json::from_slice(bytes)
                .map(Some)
                .map_err(|_| UNREADABLE.to_owned())
        }

        /// None when no login is kept. An error says nothing about whether one is.
        pub fn load(&self) -> Result<Option<Session>, String> {
            Ok(self
                .load_raw()?
                .map(|mut s| Session::new(std::mem::take(&mut s.pairs))))
        }

        pub fn save(&self, session: &Session) -> Result<(), String> {
            let saved_at_ms = now_ms();
            let comment = cf_str(&saved_at_ms.to_string())?;
            let payload = StoredLogin {
                saved_at_ms,
                pairs: session.pairs().to_vec(),
            };
            let mut plain = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
            let group = cf_str(&self.access_group)?;
            let service = cf_str(SERVICE)?;
            let account = cf_str(ACCOUNT)?;
            let data = cf_data(&plain);
            super::wipe_bytes(&mut plain);
            let data = data?;

            let query = unsafe {
                cf_dict(&[
                    (kSecClass, kSecClassGenericPassword),
                    (kSecUseDataProtectionKeychain, kCFBooleanTrue),
                    (kSecAttrAccessGroup, group.0),
                    (kSecAttrService, service.0),
                    (kSecAttrAccount, account.0),
                ])?
            };
            let attrs = unsafe {
                cf_dict(&[
                    (kSecClass, kSecClassGenericPassword),
                    (kSecUseDataProtectionKeychain, kCFBooleanTrue),
                    (kSecAttrAccessGroup, group.0),
                    (
                        kSecAttrAccessible,
                        kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
                    ),
                    (kSecAttrService, service.0),
                    (kSecAttrAccount, account.0),
                    (kSecAttrComment, comment.0),
                    (kSecValueData, data.0),
                ])?
            };
            let status = unsafe { SecItemAdd(attrs.0, ptr::null_mut()) };
            if status == ERR_SEC_SUCCESS {
                return Ok(());
            }
            if status == ERR_SEC_DUPLICATE_ITEM {
                let update = unsafe {
                    cf_dict(&[
                        (
                            kSecAttrAccessible,
                            kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
                        ),
                        (kSecAttrComment, comment.0),
                        (kSecValueData, data.0),
                    ])?
                };
                let upd = unsafe { SecItemUpdate(query.0, update.0) };
                return if upd == ERR_SEC_SUCCESS {
                    Ok(())
                } else {
                    Err(status_err(upd))
                };
            }
            if status == ERR_SEC_ITEM_NOT_FOUND {
                return Err(status_err(status));
            }
            Err(status_err(status))
        }

        fn age_from_comment(&self) -> Option<u64> {
            let group = cf_str(&self.access_group).ok()?;
            let service = cf_str(SERVICE).ok()?;
            let account = cf_str(ACCOUNT).ok()?;
            let query = unsafe {
                cf_dict(&[
                    (kSecClass, kSecClassGenericPassword),
                    (kSecUseDataProtectionKeychain, kCFBooleanTrue),
                    (kSecAttrAccessGroup, group.0),
                    (kSecAttrService, service.0),
                    (kSecAttrAccount, account.0),
                    (kSecReturnAttributes, kCFBooleanTrue),
                    (kSecMatchLimit, kSecMatchLimitOne),
                ])
                .ok()?
            };
            let mut out: CFTypeRef = ptr::null();
            let status = unsafe { SecItemCopyMatching(query.0, &raw mut out) };
            if status != ERR_SEC_SUCCESS || out.is_null() {
                if !out.is_null() {
                    let _ = CfOwned(out);
                }
                return None;
            }
            let owned = CfOwned(out);
            unsafe {
                let raw = CFDictionaryGetValue(owned.0, kSecAttrComment);
                if raw.is_null() || CFGetTypeID(raw) != CFStringGetTypeID() {
                    return None;
                }
                let len = CFStringGetLength(raw);
                let max = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
                if max <= 0 {
                    return None;
                }
                let mut buf = vec![0u8; max as usize];
                if CFStringGetCString(raw, buf.as_mut_ptr(), max, K_CF_STRING_ENCODING_UTF8) == 0 {
                    return None;
                }
                let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                std::str::from_utf8(&buf[..end]).ok()?.parse::<u64>().ok()
            }
        }

        pub(crate) fn age(&self) -> Option<Duration> {
            let saved_at_ms = self
                .age_from_comment()
                .or_else(|| self.load_raw().ok().flatten().map(|s| s.saved_at_ms))?;
            let elapsed_ms = now_ms().checked_sub(saved_at_ms)?;
            Some(Duration::from_millis(elapsed_ms))
        }

        pub(crate) fn take_turn(&self) -> Result<File, String> {
            turn(&self.folder).map_err(|error| format!("the saved login is not available: {error}"))
        }
    }
}

#[cfg(not(all(target_os = "macos", feature = "app-store")))]
mod file_vault {
    use super::{UNREADABLE, turn, wipe_bytes};
    use crate::Session;
    use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng};
    use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
    use std::fs::{self, File};
    use std::io::{ErrorKind, Write};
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
        let _turn = turn(folder);
        let _ = fs::remove_file(file_in(folder));
    }

    impl Vault {
        /// May wait on the user, where the system asks before giving out the key.
        pub fn open(folder: &Path) -> Result<Self, String> {
            let why =
                |error: keyring::Error| format!("the system keychain is not available: {error}");
            let entry = keyring::Entry::new(SERVICE, ENTRY).map_err(why)?;
            let mut key = match entry.get_secret() {
                Ok(mut raw) if raw.len() == 32 => {
                    let k = *Key::from_slice(&raw);
                    wipe_bytes(&mut raw);
                    k
                }
                // Only a missing or wrong-length key is replaced, under login.lock so two
                // processes starting together never overwrite each other's newly generated key.
                Ok(mut raw) => {
                    wipe_bytes(&mut raw);
                    Self::init_or_migrate_key(folder, &entry, why)?
                }
                Err(keyring::Error::NoEntry) => Self::init_or_migrate_key(folder, &entry, why)?,
                Err(error) => return Err(why(error)),
            };
            let cipher = XChaCha20Poly1305::new(&key);
            wipe_bytes(key.as_mut_slice());
            Ok(Self {
                file: file_in(folder),
                cipher,
            })
        }

        fn init_or_migrate_key(
            folder: &Path,
            entry: &keyring::Entry,
            why: impl Fn(keyring::Error) -> String,
        ) -> Result<Key, String> {
            let _turn = turn(folder)
                .map_err(|error| format!("the saved login is not available: {error}"))?;
            // Re-check under the lock in case another process just created or migrated the key.
            match entry.get_secret() {
                Ok(mut raw) if raw.len() == 32 => {
                    let k = *Key::from_slice(&raw);
                    wipe_bytes(&mut raw);
                    return Ok(k);
                }
                Ok(mut raw) => wipe_bytes(&mut raw),
                Err(keyring::Error::NoEntry) => {}
                Err(error) => return Err(why(error)),
            }
            let former = keyring::Entry::new(FORMER_SERVICE, ENTRY).map_err(&why)?;
            let k = match former.get_secret() {
                Ok(mut fraw) if fraw.len() == 32 => {
                    let fk = *Key::from_slice(&fraw);
                    wipe_bytes(&mut fraw);
                    fk
                }
                Ok(mut fraw) => {
                    wipe_bytes(&mut fraw);
                    XChaCha20Poly1305::generate_key(&mut OsRng)
                }
                Err(keyring::Error::NoEntry) => XChaCha20Poly1305::generate_key(&mut OsRng),
                Err(error) => return Err(why(error)),
            };
            if let Err(error) = entry.set_secret(&k) {
                let mut k = k;
                wipe_bytes(k.as_mut_slice());
                return Err(why(error));
            }
            let _ = former.delete_credential();
            Ok(k)
        }

        /// None when no login is kept. An error says nothing about whether one is.
        pub fn load(&self) -> Result<Option<Session>, String> {
            let bytes = match fs::read(&self.file) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(format!("{UNREADABLE}: {error}")),
            };
            let opened = || {
                let (nonce, sealed) = bytes.split_at_checked(NONCE_LENGTH)?;
                let nonce = XNonce::from_slice(nonce);
                let mut plain = self.cipher.decrypt(nonce, sealed).ok()?;
                let parsed = serde_json::from_slice(&plain).ok().map(Session::new);
                wipe_bytes(&mut plain);
                parsed
            };
            opened().map(Some).ok_or_else(|| UNREADABLE.to_owned())
        }

        pub fn save(&self, session: &Session) -> Result<(), String> {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let mut plain =
                serde_json::to_vec(session.pairs()).map_err(|error| error.to_string())?;
            let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
            let sealed = self.cipher.encrypt(&nonce, &plain[..]);
            wipe_bytes(&mut plain);
            let sealed = sealed.map_err(|_| "the login could not be encrypted")?;
            let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let partial = self
                .file
                .with_file_name(format!("login.{}.{seq}.tmp", std::process::id()));
            let write = || {
                let mut options = File::options();
                options.write(true).create_new(true);
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
                let mut file = options.open(&partial)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
                }
                file.write_all(&nonce)?;
                file.write_all(&sealed)?;
                file.sync_all()?;
                drop(file);
                fs::rename(&partial, &self.file)
            };
            let res = write();
            if res.is_err() {
                let _ = fs::remove_file(&partial);
            }
            res.map_err(|error: std::io::Error| error.to_string())
        }

        /// Since the login was last refreshed.
        pub(crate) fn age(&self) -> Option<Duration> {
            let written = fs::metadata(&self.file).ok()?.modified().ok()?;
            SystemTime::now().duration_since(written).ok()
        }

        /// Waits for any other process that is refreshing the login. Let go by dropping it.
        pub(crate) fn take_turn(&self) -> Result<File, String> {
            let folder = self.file.parent().unwrap_or_else(|| Path::new("."));
            turn(folder).map_err(|error| format!("the saved login is not available: {error}"))
        }
    }
}

#[cfg(not(all(target_os = "macos", feature = "app-store")))]
pub use file_vault::{Vault, forget, holds_login};
#[cfg(all(target_os = "macos", feature = "app-store"))]
pub use mac_dp_vault::{Vault, forget, holds_login};

impl Vault {
    /// Keep a new login, once any refresh of the old one is over and cannot replace it.
    pub fn keep(&self, session: &crate::Session) -> Result<(), String> {
        let _turn = self.take_turn()?;
        self.save(session)
    }
}

/// Keep the helper signature clean when unused in docs/checks.
#[allow(dead_code)]
fn _unused_duration_check(_: Duration) {}
