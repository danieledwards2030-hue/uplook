//! Requests that change the router or one of its devices, as proto3 JSON.
//! Building one sends nothing.

use crate::ip_address::normalize_ip_address;
use crate::localized::LocalizedError;
use crate::router_networks::build_networks_write;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub const MAX_NAMESERVERS: usize = 4;
/// The group the Starlink app uses for a device paused until someone resumes it.
const PERMANENT_GROUP: &str = "_permanent";
const WEEK_MINUTES: u32 = 7 * 24 * 60;

type Json = Map<String, Value>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum RouterConfigUpdate {
    CustomDns {
        nameservers: Vec<String>,
    },
    /// A `NetworksUpdate`, checked when the request is built.
    Networks(Value),
    FactoryReset,
    Bypass {
        enabled: bool,
    },
    MeshName {
        device_id: String,
        display_name: String,
    },
}

/// What the router holds now, for the changes that write a whole list back.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RouterConfigContext {
    pub networks: Vec<Value>,
    pub mesh_configs: Json,
}

/// Tidied and without repeats, or none if any is not an address or there are too many.
pub fn normalize_nameservers(nameservers: &[String]) -> Option<Vec<String>> {
    if nameservers.len() > MAX_NAMESERVERS {
        return None;
    }
    let mut normalized = Vec::new();
    for candidate in nameservers {
        let address = normalize_ip_address(candidate)?;
        if !normalized.contains(&address) {
            normalized.push(address);
        }
    }
    Some(normalized)
}

pub fn mesh_name_refusal(display_name: &str) -> Option<&'static str> {
    display_name
        .trim()
        .is_empty()
        .then_some("errors.meshNameEmpty")
}

/// Every mesh node, one renamed. The router counts `incarnation` itself.
pub fn build_mesh_configs(
    mesh_configs: &Json,
    device_id: &str,
    display_name: &str,
) -> Result<Json, LocalizedError> {
    if !mesh_configs.contains_key(device_id) {
        return Err("router does not know this mesh node".into());
    }
    let mut rebuilt = mesh_configs.clone();
    for (id, node) in &mut rebuilt {
        if let Some(fields) = node.as_object_mut() {
            fields.shift_remove("incarnation");
            if id == device_id {
                fields.insert("displayName".into(), json!(display_name));
            }
        }
    }
    Ok(rebuilt)
}

fn check_router(target_id: &str) -> Result<(), LocalizedError> {
    if target_id.starts_with("Router-") {
        Ok(())
    } else {
        Err("invalid router target id".into())
    }
}

pub fn build_router_config_request(
    target_id: &str,
    update: &RouterConfigUpdate,
    context: &RouterConfigContext,
) -> Result<Value, LocalizedError> {
    check_router(target_id)?;
    let config = match update {
        RouterConfigUpdate::FactoryReset => {
            return Ok(json!({ "targetId": target_id, "factoryReset": {} }));
        }
        RouterConfigUpdate::Networks(change) => json!({
            "networks": build_networks_write(&context.networks, change)?,
            "applyNetworks": true,
        }),
        RouterConfigUpdate::MeshName {
            device_id,
            display_name,
        } => {
            if let Some(refusal) = mesh_name_refusal(display_name) {
                return Err(refusal.into());
            }
            let nodes = build_mesh_configs(&context.mesh_configs, device_id, display_name.trim())?;
            json!({ "meshConfigs": nodes, "applyMeshConfigs": true })
        }
        RouterConfigUpdate::Bypass { enabled } => {
            json!({ "bypassMode": enabled, "applyBypassMode": true })
        }
        RouterConfigUpdate::CustomDns { nameservers } => {
            let nameservers =
                normalize_nameservers(nameservers).ok_or("invalid DNS server address")?;
            json!({ "nameservers": nameservers, "applyNameservers": true })
        }
    };
    Ok(json!({ "targetId": target_id, "wifiSetConfig": { "wifiConfig": config } }))
}

/// Every device's settings with one of them changed. A device the router has saved
/// nothing for is added from `live`, the router's own report of it.
fn client_request(
    target_id: &str,
    config: &Value,
    client_id: u64,
    live: &Value,
    unknown: &'static str,
    change: impl Fn(&mut Value),
) -> Result<Value, LocalizedError> {
    let is_client = |client: &Value| client["clientId"].as_u64() == Some(client_id);
    let mut clients = config["clientConfigs"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !clients.iter().any(is_client) {
        let mac = live["macAddress"].as_str().filter(|mac| !mac.is_empty());
        let mac = mac.filter(|_| is_client(live)).ok_or(unknown)?;
        clients.push(json!({ "clientId": client_id, "macAddress": mac }));
    }
    clients
        .iter_mut()
        .filter(|client| is_client(client))
        .for_each(change);
    check_router(target_id)?;
    Ok(json!({
        "targetId": target_id,
        "wifiSetConfig": {
            "wifiConfig": { "clientConfigs": clients, "applyClientConfigs": true },
        },
    }))
}

/// Pausing adds a block over the whole week. Any other timetable is kept.
pub fn build_router_pause_request(
    target_id: &str,
    config: &Value,
    client_id: u64,
    paused: bool,
    live: &Value,
) -> Result<Value, LocalizedError> {
    let unknown = "client is absent from router configuration and live clients";
    client_request(target_id, config, client_id, live, unknown, |client| {
        let mut schedules = client["weeklyBlockSchedules"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        schedules.retain(|schedule| schedule["groupId"] != PERMANENT_GROUP);
        if paused {
            schedules.push(json!({
                "blockRanges": [{ "startMinutes": 0, "endMinutes": WEEK_MINUTES }],
                "groupId": PERMANENT_GROUP,
            }));
        }
        client["weeklyBlockSchedules"] = json!(schedules);
    })
}

pub fn build_router_rename_request(
    target_id: &str,
    config: &Value,
    client_id: u64,
    given_name: &str,
    live: &Value,
) -> Result<Value, LocalizedError> {
    let unknown = "errors.deviceUnknownToRouter";
    client_request(target_id, config, client_id, live, unknown, |client| {
        client["givenName"] = json!(given_name);
    })
}
