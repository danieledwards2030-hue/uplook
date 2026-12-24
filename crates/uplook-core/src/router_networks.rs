//! The router's Wi-Fi networks: what can be changed, and the whole list to write back.
//!
//! A write replaces every network, so each one stays as the JSON the router gave and
//! fields this app does not know are sent back untouched. The router masks passwords
//! when read, so each network kept needs its real one typed in again.

use crate::localized::LocalizedError;
use crate::number;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const SUBNET_PRESETS: [&str; 8] = [
    "192.168.1.1/24",
    "192.168.2.1/24",
    "192.168.3.1/24",
    "192.168.4.1/24",
    "10.0.0.1/16",
    "10.1.0.1/16",
    "10.2.0.1/16",
    "10.3.0.1/16",
];
pub const MIN_PASSPHRASE: usize = 8;
pub const MAX_PASSPHRASE: usize = 63;
pub const MAX_SSID_BYTES: usize = 32;
const SPLIT_BAND: &str = "RF_2GHZ";
const MASK_CHARACTER: char = '•';
const PASSPHRASE_AUTH_KEYS: [&str; 3] = ["authWpa2", "authWpa3", "authWpa2Wpa3"];
/// What these do to an edit has never been tried, so a network with one is left alone.
const UNVERIFIED_NETWORK_FLAGS: [&str; 5] = [
    "clientIsolation",
    "captivePortal",
    "sandboxEnabled",
    "landing",
    "internal",
];
const INVALID: &str = "errors.networksRequestInvalid";

type Key = &'static str;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NetworkMode {
    Default,
    Guest,
    /// Off whenever Starlink is.
    Auto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkOptions {
    pub ssid: String,
    /// The 2.4 GHz band's own name, if it has one.
    pub split_ssid: Option<String>,
    pub hidden: bool,
    pub mode: NetworkMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkPassword {
    pub domain: String,
    pub ssid: String,
    pub password: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "lowercase")]
pub enum NetworkChange {
    Edit {
        domain: String,
        #[serde(flatten)]
        options: NetworkOptions,
        password: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subnet: Option<String>,
    },
    Add {
        #[serde(flatten)]
        options: NetworkOptions,
        password: String,
    },
    Remove {
        domain: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworksUpdate {
    pub change: NetworkChange,
    pub current_passwords: Vec<NetworkPassword>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NetworkSummary {
    pub domain: String,
    #[serde(flatten)]
    pub options: NetworkOptions,
    pub subnet: Option<String>,
    pub bands: Vec<String>,
    /// The first network, which cannot be removed.
    pub main: bool,
    pub editable: bool,
    pub secured: bool,
}

pub fn is_subnet_preset(value: &str) -> bool {
    SUBNET_PRESETS.contains(&value)
}

pub fn router_address_for_subnet(subnet: &str) -> &str {
    subnet.split('/').next().unwrap_or_default()
}

pub fn ssid_refusal(ssid: &str) -> Option<Key> {
    match ssid.trim().len() {
        0 => Some("errors.networkNameEmpty"),
        length if length > MAX_SSID_BYTES => Some("errors.networkNameTooLong"),
        _ => None,
    }
}

pub fn split_ssid_refusal(ssid: &str, split_ssid: Option<&str>) -> Option<Key> {
    let split = split_ssid?;
    let same = split.trim() == ssid.trim();
    ssid_refusal(split).or(same.then_some("errors.networkSplitNameSame"))
}

fn password_length_refusal(password: &str) -> Option<Key> {
    // Counted as the original does, in UTF-16 units.
    let length = password.encode_utf16().count();
    let fits = (MIN_PASSPHRASE..=MAX_PASSPHRASE).contains(&length);
    (!fits).then_some("errors.networkPasswordLength")
}

pub fn new_password_refusal(password: &str) -> Option<Key> {
    let printable = password.bytes().all(|byte| (0x20..=0x7e).contains(&byte));
    password_length_refusal(password).or((!printable).then_some("errors.networkPasswordCharacters"))
}

pub fn current_password_refusal(password: &str) -> Option<Key> {
    let masked = password.contains(MASK_CHARACTER);
    password_length_refusal(password).or(masked.then_some("errors.networkPasswordMasked"))
}

// ── Reading a network as the router gives it ──

fn service_sets(network: &Value) -> &[Value] {
    network["basicServiceSets"]
        .as_array()
        .map_or(&[], Vec::as_slice)
}

fn passphrase_key(set: &Value) -> Option<Key> {
    PASSPHRASE_AUTH_KEYS
        .into_iter()
        .find(|key| set[*key].get("password").is_some())
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn flag(network: &Value, name: &str) -> bool {
    network[name].as_bool().unwrap_or(false)
}

fn domain_of(network: &Value) -> Option<&str> {
    network["domain"]
        .as_str()
        .filter(|domain| !domain.is_empty())
}

fn main_ssid(network: &Value) -> &str {
    let sets = service_sets(network);
    let main = sets.iter().find(|set| set["band"] != SPLIT_BAND);
    main.or(sets.first()).map_or("", |set| text(&set["ssid"]))
}

fn split_ssid(network: &Value) -> Option<&str> {
    service_sets(network)
        .iter()
        .find(|set| set["band"] == SPLIT_BAND)
        .map(|set| text(&set["ssid"]))
        .filter(|name| *name != main_ssid(network))
}

/// None where the bands disagree.
fn hidden_of(network: &Value) -> Option<bool> {
    let mut values = service_sets(network).iter().map(|set| flag(set, "hidden"));
    let first = values.next()?;
    values.all(|value| value == first).then_some(first)
}

/// None for a combination this app would not write.
fn mode_of(network: &Value) -> Option<NetworkMode> {
    match (flag(network, "guest"), flag(network, "disableWhenOffline")) {
        (true, true) => None,
        (true, false) => Some(NetworkMode::Guest),
        (false, true) => Some(NetworkMode::Auto),
        (false, false) => Some(NetworkMode::Default),
    }
}

/// Whether every part of it is one this app can write back unchanged.
fn is_editable(network: &Value) -> bool {
    let sets = service_sets(network);
    let (main, split) = (main_ssid(network), split_ssid(network));
    let named_as_expected = |set: &Value| {
        let expected = split.filter(|_| set["band"] == SPLIT_BAND);
        set["ssid"] == expected.unwrap_or(main)
    };
    domain_of(network).is_some()
        && !UNVERIFIED_NETWORK_FLAGS
            .iter()
            .any(|name| flag(network, name))
        && !sets.is_empty()
        && sets
            .iter()
            .all(|set| passphrase_key(set).is_some() && named_as_expected(set))
        && hidden_of(network).is_some()
        && mode_of(network).is_some()
}

fn bands(network: &Value) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for set in service_sets(network) {
        let band = text(&set["band"]);
        if !band.is_empty() && !found.iter().any(|held| held == band) {
            found.push(band.to_owned());
        }
    }
    found
}

pub fn summarize_networks(networks: &[Value]) -> Vec<NetworkSummary> {
    let summary = |(index, network): (usize, &Value)| {
        Some(NetworkSummary {
            domain: domain_of(network)?.to_owned(),
            options: NetworkOptions {
                ssid: main_ssid(network).to_owned(),
                split_ssid: split_ssid(network).map(str::to_owned),
                hidden: hidden_of(network).unwrap_or(false),
                mode: mode_of(network).unwrap_or(NetworkMode::Default),
            },
            subnet: network["ipv4"].as_str().map(str::to_owned),
            bands: bands(network),
            main: index == 0,
            editable: is_editable(network),
            secured: service_sets(network)
                .iter()
                .any(|set| passphrase_key(set).is_some()),
        })
    };
    networks.iter().enumerate().filter_map(summary).collect()
}

/// One network has to stay an ordinary one, so the last may not become anything else.
pub fn mode_change_allowed(networks: &[Value], domain: Option<&str>) -> bool {
    summarize_networks(networks).iter().any(|network| {
        Some(network.domain.as_str()) != domain && network.options.mode == NetworkMode::Default
    })
}

/// The networks whose passwords must be typed in again before a write, as domain and
/// name. `changing` is the network being edited or removed.
pub fn passwords_needed<'a>(
    networks: &'a [Value],
    changing: Option<&str>,
) -> Vec<(&'a str, &'a str)> {
    networks
        .iter()
        .filter(|network| {
            service_sets(network)
                .iter()
                .any(|set| passphrase_key(set).is_some())
        })
        .filter_map(|network| Some((domain_of(network)?, main_ssid(network))))
        .filter(|(domain, _)| Some(*domain) != changing)
        .collect()
}

/// Subnets no other network uses.
pub fn subnets_available_to(networks: &[Value], domain: Option<&str>) -> Vec<&'static str> {
    let taken = |preset: &str| {
        networks
            .iter()
            .any(|network| domain_of(network) != domain && network["ipv4"] == preset)
    };
    SUBNET_PRESETS
        .into_iter()
        .filter(|preset| !taken(preset))
        .collect()
}

// ── Checking and building a write ──

/// Why a request to change the networks cannot be carried out, whatever its shape.
pub fn networks_update_refusal(update: &Value) -> Option<Key> {
    let Some(passwords) = update["currentPasswords"].as_array() else {
        return Some(INVALID);
    };
    for entry in passwords {
        let named = entry["domain"].is_string() && entry["ssid"].is_string();
        let Some(password) = entry["password"].as_str().filter(|_| named) else {
            return Some(INVALID);
        };
        if let Some(refusal) = current_password_refusal(password) {
            return Some(refusal);
        }
    }
    let change = &update["change"];
    let action = change["action"].as_str();
    if action == Some("remove") {
        return (!change["domain"].is_string()).then_some(INVALID);
    }
    let Some(password) = change["password"]
        .as_str()
        .filter(|_| matches!(action, Some("add" | "edit")))
    else {
        return Some(INVALID);
    };
    if action == Some("edit") {
        let subnet = change.get("subnet");
        if !change["domain"].is_string() || subnet.is_some_and(|subnet| !subnet.is_string()) {
            return Some(INVALID);
        }
        if subnet.is_some_and(|subnet| !is_subnet_preset(text(subnet))) {
            return Some("errors.networkSubnetUnsupported");
        }
    }
    // A name for the 2.4 GHz band may be null, but not left out.
    if change.get("splitSsid").is_none() {
        return Some(INVALID);
    }
    let Ok(options) = NetworkOptions::deserialize(change) else {
        return Some(INVALID);
    };
    ssid_refusal(&options.ssid)
        .or_else(|| split_ssid_refusal(&options.ssid, options.split_ssid.as_deref()))
        .or_else(|| new_password_refusal(password))
}

fn set_flag(object: &mut Value, name: &str, on: bool) {
    if on {
        object[name] = json!(true);
    } else if let Some(fields) = object.as_object_mut() {
        fields.shift_remove(name);
    }
}

fn service_sets_mut(network: &mut Value) -> impl Iterator<Item = &mut Value> {
    network
        .get_mut("basicServiceSets")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
}

fn apply_options(network: &mut Value, options: &NetworkOptions) {
    set_flag(network, "guest", options.mode == NetworkMode::Guest);
    set_flag(
        network,
        "disableWhenOffline",
        options.mode == NetworkMode::Auto,
    );
    for set in service_sets_mut(network) {
        let split = options
            .split_ssid
            .as_ref()
            .filter(|_| set["band"] == SPLIT_BAND);
        set["ssid"] = json!(split.unwrap_or(&options.ssid).trim());
        set_flag(set, "hidden", options.hidden);
    }
}

/// Puts the real password in place of the mask, and drops what the router fills in.
fn set_password(network: &mut Value, password: Option<&str>) -> Result<(), LocalizedError> {
    let ssid = main_ssid(network).to_owned();
    if network.get("basicServiceSets").is_none() {
        network["basicServiceSets"] = json!([]);
    }
    for set in service_sets_mut(network) {
        if let Some(fields) = set.as_object_mut() {
            fields.shift_remove("bssid");
            fields.shift_remove("ifaceName");
        }
        if let Some(key) = passphrase_key(set) {
            let password = password.ok_or_else(|| LocalizedError {
                key: "errors.networkPasswordMissing",
                vars: vec![("ssid", ssid.clone())],
            })?;
            set[key]["password"] = json!(password);
        }
    }
    Ok(())
}

fn next_domain(networks: &[Value]) -> String {
    let free = |name: &String| !networks.iter().any(|held| domain_of(held) == Some(name));
    (1..)
        .map(|index| format!("lan{index}"))
        .find(free)
        .unwrap_or_default()
}

fn next_vlan(networks: &[Value]) -> f64 {
    let vlans = networks
        .iter()
        .map(|network| number::read(network.get("vlan")));
    vlans.filter(|vlan| vlan.is_finite()).fold(100.0, f64::max) + 100.0
}

/// Every network as it should be after the change. Nothing is sent: a list that would
/// lose a password, a name or the last ordinary network is refused instead.
pub fn build_networks_write(
    networks: &[Value],
    update: &Value,
) -> Result<Vec<Value>, LocalizedError> {
    if let Some(refusal) = networks_update_refusal(update) {
        return Err(refusal.into());
    }
    let update = NetworksUpdate::deserialize(update).map_err(|_| INVALID)?;
    if networks.is_empty() {
        return Err("errors.routerNoNetworks".into());
    }
    let mut domains: Vec<&str> = networks.iter().filter_map(domain_of).collect();
    domains.sort_unstable();
    domains.dedup();
    if domains.len() != networks.len() {
        return Err("errors.networksUnrecognized".into());
    }
    let find = |domain: &str| {
        networks
            .iter()
            .position(|network| domain_of(network) == Some(domain))
            .ok_or("errors.networksChanged")
    };
    for entry in &update.current_passwords {
        if main_ssid(&networks[find(&entry.domain)?]) != entry.ssid {
            return Err("errors.networksChanged".into());
        }
    }
    let target = match &update.change {
        NetworkChange::Add { .. } => None,
        NetworkChange::Edit { domain, .. } | NetworkChange::Remove { domain } => {
            Some(find(domain)?)
        }
    };
    let others = || {
        let all = networks.iter().enumerate();
        all.filter(|(at, _)| Some(*at) != target)
            .map(|(_, network)| network)
    };
    match &update.change {
        NetworkChange::Remove { .. } if target == Some(0) => {
            return Err("errors.networkMainRemoval".into());
        }
        NetworkChange::Remove { .. } => {}
        NetworkChange::Edit { options, .. } | NetworkChange::Add { options, .. } => {
            let names = [Some(&options.ssid), options.split_ssid.as_ref()];
            let taken = names.into_iter().flatten().any(|name| {
                others()
                    .flat_map(service_sets)
                    .any(|set| text(&set["ssid"]) == name.trim())
            });
            if taken {
                return Err("errors.networkNameTaken".into());
            }
        }
    }
    if let (NetworkChange::Edit { subnet, .. }, Some(at)) = (&update.change, target) {
        if !is_editable(&networks[at]) {
            return Err("errors.networkNotEditable".into());
        }
        if let Some(subnet) = subnet
            && others().any(|network| network["ipv4"] == *subnet)
        {
            return Err("errors.networkSubnetTaken".into());
        }
    }

    let mut rebuilt = Vec::new();
    for (at, network) in networks.iter().enumerate() {
        let mut network = network.clone();
        match &update.change {
            NetworkChange::Remove { .. } if Some(at) == target => continue,
            NetworkChange::Edit {
                options,
                password,
                subnet,
                ..
            } if Some(at) == target => {
                if let Some(subnet) = subnet {
                    network["ipv4"] = json!(subnet);
                }
                apply_options(&mut network, options);
                set_password(&mut network, Some(password))?;
            }
            _ => {
                let typed = update
                    .current_passwords
                    .iter()
                    .find(|entry| Some(entry.domain.as_str()) == domain_of(&network));
                set_password(&mut network, typed.map(|entry| entry.password.as_str()))?;
            }
        }
        rebuilt.push(network);
    }
    if let NetworkChange::Add { options, password } = &update.change {
        let subnet = subnets_available_to(networks, None)
            .first()
            .copied()
            .ok_or("errors.networkNoFreeSubnet")?;
        let bands = bands(&networks[0]);
        if bands.is_empty() {
            return Err("errors.networksUnrecognized".into());
        }
        let sets: Vec<Value> = bands
            .iter()
            .map(|band| json!({ "band": band, "authWpa2": { "password": "" } }))
            .collect();
        let mut added = json!({
            "ipv4": subnet,
            "domain": next_domain(networks),
            "vlan": next_vlan(networks),
            "dhcpv4Start": 20,
            "dhcpv4End": 254,
            "dhcpv4LeaseDurationS": 3600,
            "basicServiceSets": sets,
        });
        apply_options(&mut added, options);
        set_password(&mut added, Some(password))?;
        rebuilt.push(added);
    }
    if !rebuilt
        .iter()
        .any(|network| mode_of(network) == Some(NetworkMode::Default))
    {
        return Err("errors.networkNeedsDefault".into());
    }
    // A mask written back would become the password.
    if json!(rebuilt).to_string().contains(MASK_CHARACTER) {
        return Err("errors.networkPasswordMasked".into());
    }
    Ok(rebuilt)
}

/// Whether what the router now reports shows the change it was asked to make.
pub fn network_change_visible(change: &NetworkChange, networks: &[Value]) -> bool {
    let reported = summarize_networks(networks);
    let at = |domain: &String| reported.iter().find(|network| network.domain == *domain);
    let (found, options, subnet) = match change {
        NetworkChange::Remove { domain } => return at(domain).is_none(),
        NetworkChange::Add { options, .. } => {
            let named = |network: &&NetworkSummary| network.options.ssid == options.ssid.trim();
            (reported.iter().find(named), options, None)
        }
        NetworkChange::Edit {
            domain,
            options,
            subnet,
            ..
        } => (at(domain), options, subnet.as_ref()),
    };
    let wanted = NetworkOptions {
        ssid: options.ssid.trim().to_owned(),
        split_ssid: options
            .split_ssid
            .as_ref()
            .map(|name| name.trim().to_owned()),
        ..options.clone()
    };
    found.is_some_and(|network| {
        network.options == wanted && (subnet.is_none() || network.subnet.as_ref() == subnet)
    })
}
