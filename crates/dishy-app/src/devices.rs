//! What a device on the network probably is, from its name and hardware address.

use serde_json::Value;
use std::collections::HashMap;
use std::sync::LazyLock;

/// The IEEE's register of who makes what, by the first half of an address.
static MAKERS: LazyLock<HashMap<&str, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../assets/oui.json"))
        .expect("the bundled register is valid JSON")
});

/// The first filled-in one of these fields.
pub fn first<'a>(client: &'a Value, fields: &[&str]) -> Option<&'a str> {
    fields
        .iter()
        .filter_map(|field| client[*field].as_str())
        .find(|text| !text.is_empty())
}

pub fn name(client: &Value) -> &str {
    first(client, &["givenName", "name", "ipAddress", "macAddress"]).unwrap_or("Unnamed device")
}

/// Phones and laptops often make up an address, which then names no maker.
pub fn maker(mac_address: &str) -> Option<&'static str> {
    let digits: String = mac_address
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(6)
        .collect::<String>()
        .to_lowercase();
    let made_up = || {
        let second = digits.chars().nth(1)?;
        "26ae".contains(second).then_some("Private address")
    };
    MAKERS
        .get(digits.as_str())
        .map(String::as_str)
        .or_else(made_up)
}

/// Each kind with the whole words, then the fragments, that give it away. The most
/// telling come first: a "Galaxy Watch" is no phone, and a "Console Lamp" is a lamp.
const KINDS: [(&str, &[&str], &[&str]); 8] = [
    ("Watch", &["watch"], &["applewatch"]),
    (
        "Tablet",
        &["tablet", "kindle"],
        &["ipad", "galaxy tab", "surface pro"],
    ),
    (
        "TV",
        &["tv", "firestick", "shield"],
        &[
            "appletv",
            "firetv",
            "chromecast",
            "roku",
            "bravia",
            "vizio",
            "webos",
            "smarttv",
        ],
    ),
    ("Light", &["lamp", "light", "led"], &[]),
    (
        "Console",
        &["console", "ps5", "ps4", "ps3"],
        &["playstation", "nintendo", "xbox", "steam deck", "steamdeck"],
    ),
    (
        "Phone",
        &["phone", "galaxy", "vivo", "moto"],
        &[
            "iphone", "android", "pixel", "oneplus", "xiaomi", "redmi", "huawei", "oppo",
            "motorola", "nokia",
        ],
    ),
    (
        "Laptop",
        &["xps"],
        &[
            "macbook",
            "laptop",
            "notebook",
            "thinkpad",
            "chromebook",
            "zenbook",
            "ideapad",
            "spectre",
            "elitebook",
        ],
    ),
    (
        "Computer",
        &["pc"],
        &[
            "imac",
            "mac mini",
            "mac-mini",
            "macmini",
            "mac studio",
            "macstudio",
            "desktop",
            "workstation",
        ],
    ),
];

pub fn kind(name: &str) -> Option<&'static str> {
    let name = name.to_lowercase();
    let words: Vec<_> = name.split(|c: char| !c.is_ascii_alphanumeric()).collect();
    KINDS
        .iter()
        .find(|(_, whole, part)| {
            whole.iter().any(|word| words.contains(word))
                || part.iter().any(|part| name.contains(part))
        })
        .map(|(kind, ..)| *kind)
}

pub fn band(iface: &str) -> &str {
    match iface {
        "ETH" => "Wired",
        "RF_2GHZ" => "2.4 GHz",
        "RF_5GHZ" => "5 GHz",
        "RF_5GHZ_HIGH" => "5 GHz, high",
        "" => "—",
        other => other.trim_start_matches("RF_"),
    }
}
