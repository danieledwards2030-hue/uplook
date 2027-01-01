//! Shared host-computer detection and per-dish device preferences (`device-prefs.json`),
//! used by both the desktop app and the background recorder so This Mac picks, manual
//! joins, and auto-detected addresses stay identical across both processes (items 1 & 2).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use uplook_cloud::write_private_json;
use uplook_core::client_rates::usage_key;
#[cfg(not(all(target_os = "macos", feature = "app-store")))]
use uplook_core::host_identity::identity_from_env;
use uplook_core::host_identity::{HostNetworkIdentity, client_is_host};

pub const PREFS_FILE: &str = "device-prefs.json";
/// Placeholder locally-administered MAC that macOS 27+ reportedly returns to ordinary apps.
pub const PLACEHOLDER_MAC: &str = "02:00:00:00:00:00";
const ZERO_MAC: &str = "00:00:00:00:00:00";

fn is_ignored_mac(mac: &str) -> bool {
    let lower = mac.trim().to_lowercase();
    lower.is_empty() || lower == PLACEHOLDER_MAC || lower == ZERO_MAC
}

fn is_ignored_ip(ip: &str) -> bool {
    let clean = ip.split('%').next().unwrap_or(ip).trim().to_lowercase();
    clean.is_empty()
        || clean == "0.0.0.0"
        || clean.starts_with("127.")
        || clean.starts_with("169.254.")
        || clean == "::"
        || clean == "::1"
        || clean.starts_with("fe80:")
}

/// Remove placeholder MACs (`02:00:00:00:00:00`, `00:00:00:00:00:00`) and loopback/link-local IPs.
pub fn sanitize_host_identity(mut id: HostNetworkIdentity) -> HostNetworkIdentity {
    id.mac_addresses.retain(|m| !is_ignored_mac(m));
    id.mac_addresses.sort();
    id.mac_addresses.dedup();
    id.ip_addresses.retain(|ip| !is_ignored_ip(ip));
    id.ip_addresses.sort();
    id.ip_addresses.dedup();
    id
}

/// Wrapper over `client_is_host` that always ignores `02:00:00:00:00:00` and link-local/loopback IPs.
pub fn client_matches_host(client: &Value, auto_host: &HostNetworkIdentity) -> bool {
    let clean_host = sanitize_host_identity(auto_host.clone());
    if let Some(mac) = client["macAddress"].as_str()
        && is_ignored_mac(mac)
    {
        let mut scrubbed = client.clone();
        scrubbed["macAddress"] = Value::String(String::new());
        return client_is_host(&scrubbed, &clean_host);
    }
    client_is_host(client, &clean_host)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DishDevicePrefs {
    /// Device key explicitly marked by the user as "This computer" for this dish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_client_key: Option<String>,
    /// Reversible manual joins `(from_key, to_key)` on this dish.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joined: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePrefs {
    #[serde(default)]
    dishes: HashMap<String, DishDevicePrefs>,
    /// The file is there but can't be read, so which device is this computer is not known.
    #[serde(skip)]
    unreadable: bool,
}

pub const PREFS_UNREADABLE: &str = "Refused to pause — Uplook can't read which device is this computer. Open Network to start over.";
const PREFS_LOCK_FILE: &str = "device-prefs.lock";

fn lock_prefs(folder: &Path) -> Result<std::fs::File, std::io::Error> {
    // Not truncated: Windows can refuse that while another process holds the lock.
    let file = std::fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(folder.join(PREFS_LOCK_FILE))?;
    file.lock()?;
    Ok(file)
}

impl DevicePrefs {
    pub fn load(folder: Option<&PathBuf>) -> Self {
        folder
            .map(PathBuf::as_path)
            .map(Self::load_from)
            .unwrap_or_default()
    }

    pub fn load_from(folder: &Path) -> Self {
        let _lock = lock_prefs(folder).ok();
        let damaged = || Self {
            unreadable: true,
            ..Self::default()
        };
        match std::fs::read_to_string(folder.join(PREFS_FILE)) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|_| damaged()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(_) => damaged(),
        }
    }

    pub fn is_unreadable(&self) -> bool {
        self.unreadable
    }

    /// Only when the user asked for it. A damaged file is kept beside the new one.
    pub fn save(&mut self, folder: Option<&PathBuf>) -> Result<(), String> {
        let Some(folder) = folder else {
            return Ok(());
        };
        let lock = lock_prefs(folder).map_err(|e| e.to_string())?;
        let res = (|| {
            if self.unreadable {
                uplook_cloud::set_aside(folder, PREFS_FILE).map_err(|e| e.to_string())?;
            }
            write_private_json(folder, PREFS_FILE, self).map_err(|e| e.to_string())?;
            self.unreadable = false;
            Ok(())
        })();
        let _ = lock.unlock();
        res
    }

    pub fn dish(&self, dish_id: &str) -> DishDevicePrefs {
        self.dishes.get(dish_id).cloned().unwrap_or_default()
    }

    pub fn set_host(&mut self, dish_id: &str, client_key: Option<String>) {
        self.dishes
            .entry(dish_id.to_owned())
            .or_default()
            .host_client_key = client_key;
    }

    pub fn add_join(&mut self, dish_id: &str, from_key: String, to_key: String) -> bool {
        if from_key == to_key {
            return false;
        }
        let entry = self.dishes.entry(dish_id.to_owned()).or_default();
        // Prevent cycles.
        if resolve_joined_key(&entry.joined, &to_key) == from_key {
            return false;
        }
        entry.joined.retain(|(f, _)| f != &from_key);
        entry.joined.push((from_key, to_key));
        true
    }

    pub fn undo_join(&mut self, dish_id: &str, from_key: &str) -> bool {
        let Some(entry) = self.dishes.get_mut(dish_id) else {
            return false;
        };
        let before = entry.joined.len();
        entry.joined.retain(|(f, _)| f != from_key);
        entry.joined.len() != before
    }
}

/// Follow manual join pairs safely (bounded to avoid loops).
pub fn resolve_joined_key(joined: &[(String, String)], key: &str) -> String {
    let mut current = key;
    for _ in 0..32 {
        match joined.iter().find(|(from, _)| from == current) {
            Some((_, to)) if to != current => current = to.as_str(),
            _ => break,
        }
    }
    current.to_owned()
}

/// All keys connected to `key` through manual joins (in either direction).
pub fn joined_component(joined: &[(String, String)], seed: &str) -> HashSet<String> {
    let mut group = HashSet::new();
    group.insert(seed.to_owned());
    let mut changed = true;
    while changed {
        changed = false;
        for (from, to) in joined {
            if group.contains(from) && group.insert(to.clone()) {
                changed = true;
            }
            if group.contains(to) && group.insert(from.clone()) {
                changed = true;
            }
        }
    }
    group
}

/// Every client key that represents this computer:
/// - ALL live entries matching `client_matches_host` (WiFi, Ethernet, IPv4, IPv6, real MAC)
/// - the user-picked host key for this dish (even if it differs from auto-detection)
/// - ANY record joined with any of the above.
pub fn host_key_set(
    clients: &[Value],
    auto_host: &HostNetworkIdentity,
    chosen_host: Option<&str>,
    joined: &[(String, String)],
) -> HashSet<String> {
    let clean_host = sanitize_host_identity(auto_host.clone());
    let mut keys = HashSet::new();
    if let Some(chosen) = chosen_host {
        keys.insert(chosen.to_owned());
    }
    for client in clients {
        if client_matches_host(client, &clean_host) {
            keys.insert(usage_key(
                client["clientId"].as_u64(),
                client["macAddress"].as_str(),
            ));
        }
    }
    // Expand transitively across manual joins in both directions.
    let initial: Vec<String> = keys.iter().cloned().collect();
    for k in initial {
        keys.extend(joined_component(joined, &k));
    }
    keys
}

/// True if this live client is the computer Uplook runs on (by manual choice, auto-detection, or join).
#[allow(dead_code)]
pub fn is_host_client(
    client: &Value,
    key: &str,
    auto_host: &HostNetworkIdentity,
    chosen_host: Option<&str>,
) -> bool {
    chosen_host == Some(key) || client_matches_host(client, auto_host)
}

/// Detect local IP and MAC addresses of this computer via `getifaddrs`, or
/// `GetAdaptersAddresses` on Windows (no subprocess).
/// Ignores `02:00:00:00:00:00`, `00:00:00:00:00:00`, loopback, unspecified, and link-local addresses.
/// Shared by both the desktop app and the background recorder. Never reads or logs credentials.
pub fn detect_host_identity() -> HostNetworkIdentity {
    #[cfg(not(all(target_os = "macos", feature = "app-store")))]
    if let Some(env_id) = identity_from_env(|name| std::env::var(name).ok()) {
        return sanitize_host_identity(env_id);
    }

    let mut macs = Vec::new();
    let mut ips = Vec::new();

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    read_getifaddrs(&mut macs, &mut ips);
    #[cfg(windows)]
    read_adapters(&mut macs, &mut ips);

    sanitize_host_identity(HostNetworkIdentity {
        mac_addresses: macs,
        ip_addresses: ips,
        client_id: None,
    })
}

#[cfg(windows)]
fn read_adapters(macs: &mut Vec<String>, ips: &mut Vec<String>) {
    use std::net::{Ipv4Addr, Ipv6Addr};
    use windows::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses, IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{
        ADDRESS_FAMILY, AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6,
    };

    const TOO_SMALL: u32 = 111;
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut bytes = 16 * 1024u32;
    // In `u64`s, because the entries need aligning. The size can grow between two calls.
    let mut room = Vec::new();
    let mut done = TOO_SMALL;
    for _ in 0..4 {
        room = vec![0u64; bytes.div_ceil(8) as usize];
        let first = room.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        done = unsafe {
            GetAdaptersAddresses(AF_UNSPEC.0.into(), flags, None, Some(first), &raw mut bytes)
        };
        if done != TOO_SMALL {
            break;
        }
    }
    if done != 0 {
        return;
    }
    let mut next = room.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    while let Some(adapter) = unsafe { next.as_ref() } {
        next = adapter.Next;
        if adapter.OperStatus != IfOperStatusUp || adapter.IfType == IF_TYPE_SOFTWARE_LOOPBACK {
            continue;
        }
        if adapter.PhysicalAddressLength == 6 {
            let b = &adapter.PhysicalAddress[..6];
            let mac = format!(
                "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                b[0], b[1], b[2], b[3], b[4], b[5],
            );
            if !is_ignored_mac(&mac) {
                macs.push(mac);
            }
        }
        let mut unicast = adapter.FirstUnicastAddress;
        while let Some(address) = unsafe { unicast.as_ref() } {
            unicast = address.Next;
            let socket = address.Address.lpSockaddr;
            let Ok(sock_len) = usize::try_from(address.Address.iSockaddrLength) else {
                continue;
            };
            if socket.is_null() || sock_len < std::mem::size_of::<ADDRESS_FAMILY>() {
                continue;
            }
            let family =
                unsafe { std::ptr::read_unaligned(std::ptr::addr_of!((*socket).sa_family)) };
            let ip = if family == AF_INET && sock_len >= std::mem::size_of::<SOCKADDR_IN>() {
                let sin = unsafe { std::ptr::read_unaligned(socket.cast::<SOCKADDR_IN>()) };
                let raw = unsafe { sin.sin_addr.S_un.S_addr };
                Ipv4Addr::from(u32::from_be(raw)).to_string()
            } else if family == AF_INET6 && sock_len >= std::mem::size_of::<SOCKADDR_IN6>() {
                let sin6 = unsafe { std::ptr::read_unaligned(socket.cast::<SOCKADDR_IN6>()) };
                let raw = unsafe { sin6.sin6_addr.u.Byte };
                Ipv6Addr::from(raw).to_string()
            } else {
                continue;
            };
            if !is_ignored_ip(&ip) {
                ips.push(ip);
            }
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn read_getifaddrs(macs: &mut Vec<String>, ips: &mut Vec<String>) {
    use std::net::{Ipv4Addr, Ipv6Addr};

    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&raw mut head) } != 0 || head.is_null() {
        return;
    }

    let mut cur = head;
    while !cur.is_null() {
        unsafe {
            let ifa = &*cur;
            let flags = ifa.ifa_flags as i32;
            let is_up = (flags & libc::IFF_UP) != 0;
            let is_loopback = (flags & libc::IFF_LOOPBACK) != 0;
            if is_up && !is_loopback && !ifa.ifa_addr.is_null() {
                let family = std::ptr::read_unaligned(&raw const (*ifa.ifa_addr).sa_family) as i32;
                if family == libc::AF_INET {
                    let sin = std::ptr::read_unaligned(ifa.ifa_addr.cast::<libc::sockaddr_in>());
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                    let s = ip.to_string();
                    if !is_ignored_ip(&s) {
                        ips.push(s);
                    }
                } else if family == libc::AF_INET6 {
                    let sin6 = std::ptr::read_unaligned(ifa.ifa_addr.cast::<libc::sockaddr_in6>());
                    let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                    let s = ip.to_string().to_lowercase();
                    if !is_ignored_ip(&s) {
                        ips.push(s);
                    }
                }
                #[cfg(target_os = "macos")]
                if family == libc::AF_LINK {
                    // BSD sockaddr_dl header: len(0), family(1), index(2..4), type(4), nlen(5), alen(6), slen(7), data(8..)
                    let ptr = ifa.ifa_addr.cast::<u8>();
                    let sdl_len = std::ptr::read_unaligned(ptr) as usize;
                    if sdl_len < 7 {
                        cur = ifa.ifa_next;
                        continue;
                    }
                    let nlen = std::ptr::read_unaligned(ptr.add(5)) as usize;
                    let alen = std::ptr::read_unaligned(ptr.add(6)) as usize;
                    if alen == 6 && 8 + nlen + alen <= sdl_len {
                        let bytes = std::slice::from_raw_parts(ptr.add(8 + nlen), 6);
                        let mac = format!(
                            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5],
                        );
                        if !is_ignored_mac(&mac) {
                            macs.push(mac);
                        }
                    }
                }
                #[cfg(target_os = "linux")]
                if family == libc::AF_PACKET {
                    let sll = std::ptr::read_unaligned(ifa.ifa_addr.cast::<libc::sockaddr_ll>());
                    if sll.sll_halen == 6 {
                        let b = &sll.sll_addr[..6];
                        let mac = format!(
                            "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                            b[0], b[1], b[2], b[3], b[4], b[5],
                        );
                        if !is_ignored_mac(&mac) {
                            macs.push(mac);
                        }
                    }
                }
            }
            cur = ifa.ifa_next;
        }
    }
    unsafe { libc::freeifaddrs(head) };
}
