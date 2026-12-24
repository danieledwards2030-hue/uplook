//! Reading typed-in addresses, and where the dish and router may be found.

use crate::router_networks::{SUBNET_PRESETS, router_address_for_subnet};

pub const DISH_LAN_ADDRESS: &str = "192.168.100.1";
pub const DISH_PORT: u16 = 9201;
pub const ROUTER_LAN_ADDRESS: &str = "192.168.1.1";
pub const ROUTER_PORT: u16 = 9001;
const HANDLE_PATH: &str = "/SpaceX.API.Device.Device/Handle";

/// The eight groups of an IPv6 address, zone dropped and `::` filled in.
pub fn expand_ipv6(address: &str) -> Option<[String; 8]> {
    let bare = address.split('%').next()?.trim().to_lowercase();
    if bare.is_empty() || bare.contains('.') {
        return None;
    }
    let groups = |part: &str| -> Vec<String> {
        if part.is_empty() {
            return Vec::new();
        }
        part.split(':').map(str::to_owned).collect()
    };
    let halves: Vec<&str> = bare.split("::").collect();
    let full = match halves[..] {
        [whole] => groups(whole),
        [left, right] => {
            let (mut full, right) = (groups(left), groups(right));
            let gap = 8usize.checked_sub(full.len() + right.len())?;
            full.extend(std::iter::repeat_n("0".to_owned(), gap));
            full.extend(right);
            full
        }
        _ => return None,
    };
    let is_group = |group: &String| {
        (1..=4).contains(&group.len()) && group.bytes().all(|byte| byte.is_ascii_hexdigit())
    };
    full.iter()
        .all(is_group)
        .then(|| full.try_into().ok())
        .flatten()
}

/// Four plain decimal octets. A leading zero is refused: some readers take it as octal.
fn parse_ipv4(address: &str) -> Option<u32> {
    let octets: Vec<&str> = address.split('.').collect();
    if octets.len() != 4 {
        return None;
    }
    octets.iter().try_fold(0u32, |value, octet| {
        let plain = (1..=3).contains(&octet.len())
            && octet.bytes().all(|byte| byte.is_ascii_digit())
            && (octet.len() == 1 || !octet.starts_with('0'));
        let octet: u8 = plain.then(|| octet.parse().ok()).flatten()?;
        Some(value << 8 | u32::from(octet))
    })
}

/// The address someone typed, tidied: brackets and zone dropped, IPv6 in lower case.
pub fn normalize_ip_address(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let bare = trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .map_or(trimmed, str::trim);
    if parse_ipv4(bare).is_some() {
        return Some(bare.to_owned());
    }
    let without_zone = bare.split('%').next()?;
    expand_ipv6(without_zone).map(|_| without_zone.to_lowercase())
}

pub fn origin_for(address: &str, port: u16) -> String {
    if address.contains(':') {
        format!("http://[{address}]:{port}")
    } else {
        format!("http://{address}:{port}")
    }
}

/// Where the dish answers: the address in the settings if it is one, else the usual one.
pub fn dish_origin(configured: Option<&str>) -> String {
    let configured = configured.and_then(normalize_ip_address);
    origin_for(configured.as_deref().unwrap_or(DISH_LAN_ADDRESS), DISH_PORT)
}

pub fn dish_handle_url(configured: Option<&str>) -> String {
    dish_origin(configured) + HANDLE_PATH
}

/// Whether a network prefix can be the router's: unique local or global, and not
/// link-local, multicast or loopback.
fn is_derivable(first_group: &str) -> bool {
    let first = u16::from_str_radix(first_group, 16).unwrap_or(0);
    first & 0xfe00 == 0xfc00 || first & 0xe000 == 0x2000
}

fn push_new(list: &mut Vec<String>, item: String) {
    if !list.contains(&item) {
        list.push(item);
    }
}

/// The router's likely IPv6 addresses, from this machine's own.
pub fn router_addresses_from(own_ips: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    for groups in own_ips.iter().filter_map(|ip| expand_ipv6(ip)) {
        if is_derivable(&groups[0]) {
            push_new(&mut found, format!("{}::1", groups[..4].join(":")));
        }
    }
    found
}

/// The router's address if this machine's, given as `address/prefix`, is on one of
/// the subnets a Starlink router can use.
pub fn preset_router_address(own_cidr: &str) -> Option<&'static str> {
    let (address, prefix) = own_cidr.split_once('/')?;
    let prefix = prefix.split('/').next()?;
    let own = parse_ipv4(address)?;
    SUBNET_PRESETS
        .iter()
        .filter(|subnet| {
            subnet
                .split_once('/')
                .is_some_and(|(_, held)| held == prefix)
        })
        .map(|subnet| router_address_for_subnet(subnet))
        .find(|router| {
            let host_bits = 32 - prefix.parse::<u32>().unwrap_or(0);
            parse_ipv4(router).is_some_and(|router| own >> host_bits == router >> host_bits)
        })
}

/// Where to look for the router, likeliest first. A configured address is the only one.
pub fn router_origins_from(own_ips: &[String], configured: Option<&str>) -> Vec<String> {
    if let Some(address) = configured.and_then(normalize_ip_address) {
        return vec![origin_for(&address, ROUTER_PORT)];
    }
    let mut presets: Vec<&str> = own_ips
        .iter()
        .filter_map(|ip| preset_router_address(ip))
        .collect();
    if presets.contains(&ROUTER_LAN_ADDRESS) {
        presets.insert(0, ROUTER_LAN_ADDRESS);
    } else {
        presets.push(ROUTER_LAN_ADDRESS);
    }
    let derived = router_addresses_from(own_ips);
    let mut origins = Vec::new();
    for address in presets
        .into_iter()
        .chain(derived.iter().map(String::as_str))
    {
        push_new(&mut origins, origin_for(address, ROUTER_PORT));
    }
    origins
}
