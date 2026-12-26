//! Shared helpers for Uplook Mac App Store Trials A & B.
//! - Keeps ALL files inside `<App Group>/trial/`.
//! - Uses direct `Security.framework` `SecItem*` with `kSecUseDataProtectionKeychain`,
//!   shared `kSecAttrAccessGroup` (`<TEAM_ID>.net.etherealpulse.uplook`), and
//!   `kSecAttrAccessibleAfterFirstUnlock` so the recorder works while the screen is locked.
//! - Uses `libc::getifaddrs` (no `ifconfig` subprocess) and masks addresses for display.
//! - Uses `UNUserNotificationCenter` completion handlers for permission and delivery.

use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[allow(dead_code)]
pub const APP_GROUP: &str = "group.net.etherealpulse.uplook.shared";
#[allow(dead_code)]
pub const KEYCHAIN_SERVICE: &str = "net.etherealpulse.uplook.trial";
#[allow(dead_code)]
pub const KEYCHAIN_ACCOUNT: &str = "trial-secret";
#[allow(dead_code)]
pub const KEYCHAIN_GROUP_SUFFIX: &str = "net.etherealpulse.uplook";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct HostAddrSummary {
    pub ip_found: bool,
    pub ip_count: usize,
    pub ip_sample: String,
    pub mac_found: bool,
    pub mac_count: usize,
    pub mac_sample: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NotifyResult {
    pub bundle_id: String,
    pub auth_status: String,
    pub auth_granted: Option<bool>,
    pub auth_error: Option<String>,
    pub delivery_ok: Option<bool>,
    pub delivery_error: Option<String>,
    pub at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GapRecord {
    pub from_ms: u64,
    pub to_ms: u64,
    pub gap_s: u64,
    pub pid: u32,
    pub app_was_closed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TrialEvent {
    pub kind: String,
    pub pid: u32,
    pub at_ms: u64,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TrialEvents {
    pub starts: Vec<TrialEvent>,
    pub duplicates: Vec<TrialEvent>,
    pub gaps: Vec<GapRecord>,
    pub max_gap_s: u64,
    pub recorded_while_app_closed: bool,
    pub last_app_open_ms: u64,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OffCheck {
    pub turned_off_at_ms: u64,
    pub recorder_pid_at_off: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Heartbeat {
    pub pid: u32,
    pub started_ms: u64,
    pub last_ms: u64,
    pub count: u64,
    pub boot_id: String,
    pub keychain_value: Option<String>,
    pub keychain_error: Option<String>,
    pub lock_busy_seen: bool,
    pub notify_result: Option<NotifyResult>,
    pub host_addrs: HostAddrSummary,
    pub exited_cleanly: bool,
    pub last_crash_request_pid: Option<u32>,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn write_atomic(path: &Path, text: &str) {
    let tmp = path.with_extension("tmp");
    if let Ok(mut f) = File::create(&tmp)
        && f.write_all(text.as_bytes()).is_ok()
        && f.sync_all().is_ok()
    {
        let _ = fs::rename(&tmp, path);
    }
}

pub fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn write_json<T: Serialize>(path: &Path, val: &T) {
    if let Ok(text) = serde_json::to_string_pretty(val) {
        write_atomic(path, &text);
    }
}

#[cfg(target_os = "macos")]
pub fn trial_dir() -> Option<PathBuf> {
    use objc2_foundation::{NSFileManager, NSString};
    let fm = NSFileManager::defaultManager();
    let gid = NSString::from_str(APP_GROUP);
    let url = fm.containerURLForSecurityApplicationGroupIdentifier(&gid)?;
    let path = url.path()?;
    Some(PathBuf::from(path.to_string()).join("trial"))
}

#[cfg(not(target_os = "macos"))]
pub fn trial_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".uplook-mas-trial"))
}

#[cfg(target_os = "macos")]
pub fn current_bundle_id() -> String {
    use objc2_foundation::NSBundle;
    NSBundle::mainBundle()
        .bundleIdentifier()
        .map(|s| s.to_string())
        .unwrap_or_else(|| "unknown".into())
}

#[cfg(not(target_os = "macos"))]
#[allow(dead_code)]
pub fn current_bundle_id() -> String {
    "non-macos".into()
}

#[cfg(target_os = "macos")]
pub fn read_team_id() -> Option<String> {
    use objc2_foundation::{NSBundle, NSString};
    let info = NSBundle::mainBundle().infoDictionary()?;
    let key = NSString::from_str("UplookTeamID");
    let obj = info.objectForKey(&key)?;
    let s = obj.downcast::<NSString>().ok()?.to_string();
    let trimmed = s.trim();
    (!trimmed.is_empty() && !trimmed.starts_with("__")).then(|| trimmed.to_owned())
}

#[cfg(not(target_os = "macos"))]
#[allow(dead_code)]
pub fn read_team_id() -> Option<String> {
    None
}

#[cfg(target_os = "macos")]
pub fn boot_id() -> String {
    use std::ffi::CStr;
    let mut tv = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let mut size = std::mem::size_of::<libc::timeval>();
    let name = CStr::from_bytes_with_nul(b"kern.boottime\0").expect("nul");
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&raw mut tv).cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc == 0 {
        format!("{}.{}", tv.tv_sec, tv.tv_usec)
    } else {
        "unknown".into()
    }
}

#[cfg(not(target_os = "macos"))]
pub fn boot_id() -> String {
    "non-macos".into()
}

/// Inspect local network interfaces via `getifaddrs` (no `ifconfig` subprocess).
/// Masks IP and MAC addresses so full real addresses are never shown on screen.
#[cfg(target_os = "macos")]
pub fn probe_host_addresses() -> HostAddrSummary {
    use std::net::{Ipv4Addr, Ipv6Addr};

    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    let rc = unsafe { libc::getifaddrs(&raw mut head) };
    if rc != 0 {
        return HostAddrSummary {
            error: Some(format!(
                "getifaddrs failed: {}",
                std::io::Error::last_os_error()
            )),
            ..Default::default()
        };
    }

    let mut ip_samples = Vec::new();
    let mut mac_samples = Vec::new();
    let mut cur = head;
    while !cur.is_null() {
        unsafe {
            let ifa = &*cur;
            let flags = ifa.ifa_flags as i32;
            let is_loopback = (flags & libc::IFF_LOOPBACK) != 0;
            let is_up = (flags & libc::IFF_UP) != 0;
            if is_up && !is_loopback && !ifa.ifa_addr.is_null() {
                let family = (*ifa.ifa_addr).sa_family as i32;
                if family == libc::AF_INET {
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                    if !ip.is_loopback() && !ip.is_unspecified() {
                        let o = ip.octets();
                        let masked = format!("{}.{}.*.*", o[0], o[1]);
                        if !ip_samples.contains(&masked) {
                            ip_samples.push(masked);
                        }
                    }
                } else if family == libc::AF_INET6 {
                    let sin6 = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                    let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                    if !ip.is_loopback() && !ip.is_unspecified() {
                        let seg = ip.segments();
                        let masked = format!("{:x}::*", seg[0]);
                        if !ip_samples.contains(&masked) {
                            ip_samples.push(masked);
                        }
                    }
                } else if family == libc::AF_LINK {
                    let sdl = &*(ifa.ifa_addr as *const libc::sockaddr_dl);
                    let alen = sdl.sdl_alen as usize;
                    let nlen = sdl.sdl_nlen as usize;
                    if alen == 6 && nlen + alen <= sdl.sdl_data.len() {
                        let bytes = &sdl.sdl_data[nlen..nlen + 6];
                        let b = [
                            bytes[0] as u8,
                            bytes[1] as u8,
                            bytes[2] as u8,
                            bytes[3] as u8,
                            bytes[4] as u8,
                            bytes[5] as u8,
                        ];
                        if b.iter().any(|&v| v != 0) {
                            let masked = format!("**:**:**:**:{:02x}:{:02x}", b[4], b[5]);
                            if !mac_samples.contains(&masked) {
                                mac_samples.push(masked);
                            }
                        }
                    }
                }
            }
            cur = ifa.ifa_next;
        }
    }
    unsafe { libc::freeifaddrs(head) };

    HostAddrSummary {
        ip_found: !ip_samples.is_empty(),
        ip_count: ip_samples.len(),
        ip_sample: ip_samples.first().cloned().unwrap_or_default(),
        mac_found: !mac_samples.is_empty(),
        mac_count: mac_samples.len(),
        mac_sample: mac_samples.first().cloned().unwrap_or_default(),
        error: None,
    }
}

#[cfg(not(target_os = "macos"))]
#[allow(dead_code)]
pub fn probe_host_addresses() -> HostAddrSummary {
    HostAddrSummary {
        error: Some("macOS only".into()),
        ..Default::default()
    }
}

// --- Direct Security.framework Data Protection Keychain (macOS only) ---

#[cfg(target_os = "macos")]
mod dp_keychain {
    use super::{KEYCHAIN_ACCOUNT, KEYCHAIN_GROUP_SUFFIX, KEYCHAIN_SERVICE};
    use std::ffi::c_void;
    use std::ptr;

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
        static kSecAttrAccessGroup: CFStringRef;
        static kSecAttrAccessible: CFStringRef;
        static kSecAttrAccessibleAfterFirstUnlock: CFStringRef;
        static kSecUseDataProtectionKeychain: CFStringRef;
        static kSecValueData: CFStringRef;
        static kSecReturnData: CFStringRef;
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
            Err("CFStringCreateWithBytes failed".into())
        } else {
            Ok(CfOwned(p))
        }
    }

    fn cf_data(bytes: &[u8]) -> Result<CfOwned, String> {
        let p =
            unsafe { CFDataCreate(kCFAllocatorDefault, bytes.as_ptr(), bytes.len() as CFIndex) };
        if p.is_null() {
            Err("CFDataCreate failed".into())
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
            Err("CFDictionaryCreate failed".into())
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
            Some(d) => format!("OSStatus {status}: {d}"),
            None => format!("OSStatus {status}"),
        }
    }

    fn access_group() -> Result<String, String> {
        let team = super::read_team_id().ok_or_else(|| {
            "Missing UplookTeamID in Info.plist for Keychain access group".to_owned()
        })?;
        Ok(format!("{team}.{KEYCHAIN_GROUP_SUFFIX}"))
    }

    pub fn set(value: &str) -> Result<(), String> {
        let group = cf_str(&access_group()?)?;
        let service = cf_str(KEYCHAIN_SERVICE)?;
        let account = cf_str(KEYCHAIN_ACCOUNT)?;
        let data = cf_data(value.as_bytes())?;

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
                (kSecAttrAccessible, kSecAttrAccessibleAfterFirstUnlock),
                (kSecAttrService, service.0),
                (kSecAttrAccount, account.0),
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
                    (kSecAttrAccessible, kSecAttrAccessibleAfterFirstUnlock),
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
        Err(status_err(status))
    }

    pub fn get() -> Result<String, String> {
        let group = cf_str(&access_group()?)?;
        let service = cf_str(KEYCHAIN_SERVICE)?;
        let account = cf_str(KEYCHAIN_ACCOUNT)?;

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
        if status != ERR_SEC_SUCCESS {
            return Err(status_err(status));
        }
        let owned = CfOwned(out);
        let bytes = unsafe {
            let len = CFDataGetLength(owned.0);
            let p = CFDataGetBytePtr(owned.0);
            if p.is_null() || len < 0 {
                return Err("Keychain returned empty data".into());
            }
            std::slice::from_raw_parts(p, len as usize)
        };
        String::from_utf8(bytes.to_vec()).map_err(|_| "Keychain value was not valid UTF-8".into())
    }

    pub fn delete() -> Result<(), String> {
        let group = cf_str(&access_group()?)?;
        let service = cf_str(KEYCHAIN_SERVICE)?;
        let account = cf_str(KEYCHAIN_ACCOUNT)?;

        let query = unsafe {
            cf_dict(&[
                (kSecClass, kSecClassGenericPassword),
                (kSecUseDataProtectionKeychain, kCFBooleanTrue),
                (kSecAttrAccessGroup, group.0),
                (kSecAttrService, service.0),
                (kSecAttrAccount, account.0),
            ])?
        };
        let status = unsafe { SecItemDelete(query.0) };
        if status == ERR_SEC_SUCCESS || status == ERR_SEC_ITEM_NOT_FOUND {
            Ok(())
        } else {
            Err(status_err(status))
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(dead_code)]
pub fn keychain_set(value: &str) -> Result<(), String> {
    dp_keychain::set(value)
}

#[cfg(not(target_os = "macos"))]
#[allow(dead_code)]
pub fn keychain_set(_value: &str) -> Result<(), String> {
    Err("macOS only".into())
}

#[cfg(target_os = "macos")]
#[allow(dead_code)]
pub fn keychain_get() -> Result<String, String> {
    dp_keychain::get()
}

#[cfg(not(target_os = "macos"))]
#[allow(dead_code)]
pub fn keychain_get() -> Result<String, String> {
    Err("macOS only".into())
}

#[cfg(target_os = "macos")]
#[allow(dead_code)]
pub fn keychain_delete() -> Result<(), String> {
    dp_keychain::delete()
}

#[cfg(not(target_os = "macos"))]
#[allow(dead_code)]
pub fn keychain_delete() -> Result<(), String> {
    Ok(())
}

// --- UNUserNotificationCenter with real completion handlers (macOS only) ---

#[cfg(target_os = "macos")]
fn auth_status_label(status: isize) -> &'static str {
    match status {
        0 => "Not determined",
        1 => "Denied",
        2 => "Authorized",
        3 => "Provisional",
        4 => "Ephemeral",
        _ => "Unknown",
    }
}

#[cfg(target_os = "macos")]
#[link(name = "UserNotifications", kind = "framework")]
unsafe extern "C" {}

#[cfg(target_os = "macos")]
pub fn request_and_post_notification(
    title: &str,
    body: &str,
    on_done: impl Fn(NotifyResult) + Send + 'static,
) {
    use block2::RcBlock;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{msg_send, rc::Retained};
    use objc2_foundation::{NSError, NSString};
    use std::ptr::NonNull;
    use std::sync::{Arc, Mutex};

    let bundle_id = current_bundle_id();
    let title = title.to_owned();
    let body = body.to_owned();
    let cb = Arc::new(Mutex::new(Some(
        Box::new(on_done) as Box<dyn Fn(NotifyResult) + Send>
    )));

    let Some(center_cls) = AnyClass::get(c"UNUserNotificationCenter") else {
        if let Some(done) = cb.lock().ok().and_then(|mut g| g.take()) {
            done(NotifyResult {
                bundle_id,
                auth_status: "Unavailable".into(),
                auth_granted: Some(false),
                auth_error: Some("UNUserNotificationCenter class not loaded".into()),
                delivery_ok: Some(false),
                delivery_error: Some("UNUserNotificationCenter class not loaded".into()),
                at_ms: now_ms(),
            });
        }
        return;
    };

    unsafe {
        let center: Retained<AnyObject> = msg_send![center_cls, currentNotificationCenter];
        // UNAuthorizationOptionSound (1 << 1) | UNAuthorizationOptionAlert (1 << 2)
        let opts: usize = (1 << 1) | (1 << 2);

        let cb_auth = Arc::clone(&cb);
        let auth_block = RcBlock::new(move |granted: Bool, err: *mut NSError| {
            let auth_granted = granted.as_bool();
            let auth_error = if err.is_null() {
                None
            } else {
                Some((*err).localizedDescription().to_string())
            };

            let center2: Retained<AnyObject> = msg_send![center_cls, currentNotificationCenter];
            let bundle_id2 = bundle_id.clone();
            let title2 = title.clone();
            let body2 = body.clone();
            let cb_settings = Arc::clone(&cb_auth);

            let settings_block = RcBlock::new(move |settings: NonNull<AnyObject>| {
                let status_raw: isize = msg_send![settings.as_ref(), authorizationStatus];
                let status_str = auth_status_label(status_raw).to_owned();

                if !auth_granted {
                    if let Some(done) = cb_settings.lock().ok().and_then(|mut g| g.take()) {
                        done(NotifyResult {
                            bundle_id: bundle_id2.clone(),
                            auth_status: status_str,
                            auth_granted: Some(false),
                            auth_error: auth_error.clone(),
                            delivery_ok: Some(false),
                            delivery_error: Some(
                                auth_error
                                    .clone()
                                    .unwrap_or_else(|| "Permission not granted".into()),
                            ),
                            at_ms: now_ms(),
                        });
                    }
                    return;
                }

                let (Some(content_cls), Some(sound_cls), Some(req_cls)) = (
                    AnyClass::get(c"UNMutableNotificationContent"),
                    AnyClass::get(c"UNNotificationSound"),
                    AnyClass::get(c"UNNotificationRequest"),
                ) else {
                    if let Some(done) = cb_settings.lock().ok().and_then(|mut g| g.take()) {
                        done(NotifyResult {
                            bundle_id: bundle_id2.clone(),
                            auth_status: status_str,
                            auth_granted: Some(true),
                            auth_error: auth_error.clone(),
                            delivery_ok: Some(false),
                            delivery_error: Some("Missing notification classes".into()),
                            at_ms: now_ms(),
                        });
                    }
                    return;
                };

                let content: Retained<AnyObject> = msg_send![content_cls, new];
                let ns_title = NSString::from_str(&title2);
                let ns_body = NSString::from_str(&body2);
                let (): () = msg_send![&content, setTitle: &*ns_title];
                let (): () = msg_send![&content, setBody: &*ns_body];
                let sound: Retained<AnyObject> = msg_send![sound_cls, defaultSound];
                let (): () = msg_send![&content, setSound: &*sound];
                let id = NSString::from_str(&format!("uplook-trial-{}", now_ms()));
                let nil_trigger: *const AnyObject = std::ptr::null();
                let req: Retained<AnyObject> = msg_send![
                    req_cls,
                    requestWithIdentifier: &*id,
                    content: &*content,
                    trigger: nil_trigger
                ];

                let cb_deliver = Arc::clone(&cb_settings);
                let bundle_id3 = bundle_id2.clone();
                let status_str2 = status_str.clone();
                let auth_err2 = auth_error.clone();
                let deliver_block = RcBlock::new(move |del_err: *mut NSError| {
                    let delivery_error = if del_err.is_null() {
                        None
                    } else {
                        Some((*del_err).localizedDescription().to_string())
                    };
                    if let Some(done) = cb_deliver.lock().ok().and_then(|mut g| g.take()) {
                        done(NotifyResult {
                            bundle_id: bundle_id3.clone(),
                            auth_status: status_str2.clone(),
                            auth_granted: Some(true),
                            auth_error: auth_err2.clone(),
                            delivery_ok: Some(delivery_error.is_none()),
                            delivery_error,
                            at_ms: now_ms(),
                        });
                    }
                });
                let center3: Retained<AnyObject> = msg_send![center_cls, currentNotificationCenter];
                let (): () = msg_send![
                    &center3,
                    addNotificationRequest: &*req,
                    withCompletionHandler: &*deliver_block
                ];
            });
            let (): () = msg_send![
                &center2,
                getNotificationSettingsWithCompletionHandler: &*settings_block
            ];
        });
        let (): () = msg_send![
            &center,
            requestAuthorizationWithOptions: opts,
            completionHandler: &*auth_block
        ];
    }
}

#[cfg(not(target_os = "macos"))]
#[allow(dead_code)]
pub fn request_and_post_notification(
    _title: &str,
    _body: &str,
    on_done: impl Fn(NotifyResult) + Send + 'static,
) {
    on_done(NotifyResult {
        bundle_id: current_bundle_id(),
        auth_status: "Unsupported".into(),
        auth_granted: Some(false),
        auth_error: Some("macOS only".into()),
        delivery_ok: Some(false),
        delivery_error: Some("macOS only".into()),
        at_ms: now_ms(),
    });
}
