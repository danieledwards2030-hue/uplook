//! Which of the router's devices is this machine, so that it never pauses itself.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostNetworkIdentity {
    pub mac_addresses: Vec<String>,
    pub ip_addresses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<u64>,
}

/// Lower case, with an IPv4 address inside an IPv6 one taken out.
fn normalize_address(address: &str) -> String {
    let address = address.to_lowercase();
    match address.strip_prefix("::ffff:") {
        Some(inner) => inner.to_owned(),
        None => address,
    }
}

fn split_list(value: Option<String>) -> Vec<String> {
    value
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(normalize_address)
        .collect()
}

fn distinct(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for item in items {
        if !kept.contains(&item) {
            kept.push(item);
        }
    }
    kept
}

fn without_prefix(address: &str) -> String {
    address.split('/').next().unwrap_or_default().to_owned()
}

/// What `HOST_LAN_IP` and `HOST_MAC` say, for a recorder in a container that cannot
/// see the real interfaces.
pub fn identity_from_env(read: impl Fn(&str) -> Option<String>) -> Option<HostNetworkIdentity> {
    let addresses = split_list(read("HOST_LAN_IP"));
    let identity = HostNetworkIdentity {
        ip_addresses: distinct(addresses.iter().map(|ip| without_prefix(ip))),
        mac_addresses: distinct(split_list(read("HOST_MAC"))),
        client_id: None,
    };
    let known = !identity.ip_addresses.is_empty() || !identity.mac_addresses.is_empty();
    known.then_some(identity)
}

/// The same addresses for finding the router, where IPv4 needs its subnet kept.
pub fn router_search_addresses_from_env(read: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let addresses = split_list(read("HOST_LAN_IP")).into_iter();
    distinct(addresses.map(|ip| {
        if ip.contains(':') {
            without_prefix(&ip)
        } else {
            ip
        }
    }))
}

/// Whether one of the router's clients, as it reports them, is this machine.
pub fn client_is_host(client: &Value, host: &HostNetworkIdentity) -> bool {
    if host.client_id.is_some() && client["clientId"].as_u64() == host.client_id {
        return true;
    }
    let mac = client["macAddress"].as_str().filter(|mac| !mac.is_empty());
    if mac.is_some_and(|mac| {
        host.mac_addresses
            .iter()
            .any(|held| held.eq_ignore_ascii_case(mac))
    }) {
        return true;
    }
    let ipv6 = client["ipv6Addresses"].as_array().into_iter().flatten();
    std::iter::once(&client["ipAddress"])
        .chain(ipv6)
        .filter_map(Value::as_str)
        .filter(|address| !address.is_empty())
        .any(|address| {
            let address = normalize_address(address);
            host.ip_addresses
                .iter()
                .any(|held| normalize_address(held) == address)
        })
}
