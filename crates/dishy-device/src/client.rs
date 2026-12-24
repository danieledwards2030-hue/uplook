use crate::{Schema, grpc_web, grpc_web::GrpcWebError};
use serde_json::{Value, json};
use std::time::Duration;

pub const DISH_HANDLE_URL: &str = "http://192.168.100.1:9201/SpaceX.API.Device.Device/Handle";
pub const ROUTER_HANDLE_URL: &str = "http://192.168.1.1:9001/SpaceX.API.Device.Device/Handle";

/// The router's `get_ping`. Calling it was followed by watchdog reboots in every
/// trial the original project ran, so nothing here may send it.
const GET_PING: u32 = 1009;

/// Every request field this client may send. Anything else is refused unsent.
mod field {
    pub const REBOOT: u32 = 1001;
    pub const GET_STATUS: u32 = 1004;
    pub const GET_HISTORY: u32 = 1007;
    pub const GET_DEVICE_INFO: u32 = 1008;
    pub const FACTORY_RESET: u32 = 1011;
    pub const GET_LOCATION: u32 = 1017;
    pub const GET_RADIO_STATS: u32 = 1036;
    pub const DISH_STOW: u32 = 2002;
    pub const DISH_GET_OBSTRUCTION_MAP: u32 = 2008;
    pub const DISH_GET_CONFIG: u32 = 2011;
    pub const DISH_CLEAR_OBSTRUCTION_MAP: u32 = 2017;
    pub const DISH_FACTORY_RESET: u32 = 2021;
    pub const WIFI_GET_CLIENTS: u32 = 3002;
    pub const WIFI_GET_CONFIG: u32 = 3009;
    pub const GET_DIAGNOSTICS: u32 = 6000;

    pub const ALLOWED: [u32; 15] = [
        REBOOT,
        GET_STATUS,
        GET_HISTORY,
        GET_DEVICE_INFO,
        FACTORY_RESET,
        GET_LOCATION,
        GET_RADIO_STATS,
        DISH_STOW,
        DISH_GET_OBSTRUCTION_MAP,
        DISH_GET_CONFIG,
        DISH_CLEAR_OBSTRUCTION_MAP,
        DISH_FACTORY_RESET,
        WIFI_GET_CLIENTS,
        WIFI_GET_CONFIG,
        GET_DIAGNOSTICS,
    ];
}

const _: () = {
    let mut i = 0;
    while i < field::ALLOWED.len() {
        assert!(
            field::ALLOWED[i] != GET_PING,
            "get_ping must never be sendable"
        );
        i += 1;
    }
};

/// `{ bool = 1 }` set to true.
const FLAG_ONE: &[u8] = &[0x08, 0x01];

#[derive(Debug, Clone, PartialEq)]
pub enum DeviceError {
    /// The device, or whatever answered in its place, reported a failure.
    Grpc(GrpcWebError),
    /// Nothing answered, or not in time.
    Unreachable(String),
    /// The answer is not a message this schema can read.
    Unreadable(String),
    /// Never sent: the request field is not on this client's list.
    Refused(u32),
}

impl std::fmt::Display for DeviceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Grpc(error) => error.fmt(f),
            Self::Unreachable(why) => write!(f, "no answer from the device: {why}"),
            Self::Unreadable(why) => write!(f, "unreadable answer from the device: {why}"),
            Self::Refused(field) => write!(f, "request field {field} is not allowed"),
        }
    }
}
impl std::error::Error for DeviceError {}

impl From<GrpcWebError> for DeviceError {
    fn from(error: GrpcWebError) -> Self {
        Self::Grpc(error)
    }
}

type Reply = Result<Value, DeviceError>;

/// A blocking client for one device. Call it from a worker thread.
#[derive(Clone)]
pub struct DeviceClient {
    url: String,
    schema: Schema,
    http: ureq::Agent,
}

fn encode_request(field: u32, body: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(8 + body.len());
    prost::encoding::encode_key(
        field,
        prost::encoding::WireType::LengthDelimited,
        &mut bytes,
    );
    prost::encoding::encode_varint(body.len() as u64, &mut bytes);
    bytes.extend_from_slice(body);
    bytes
}

/// Follow a path of object keys, or give what the firmware's omission means.
fn pick(mut reply: Value, path: &[&str], missing: Value) -> Value {
    for key in path {
        match reply.get_mut(key) {
            Some(inner) => reply = inner.take(),
            None => return missing,
        }
    }
    reply
}

impl DeviceClient {
    pub fn new(url: impl Into<String>, schema: Schema, timeout: Duration) -> Self {
        let http = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            // The devices are on the LAN; a system proxy could only get in the way.
            .proxy(None)
            .max_redirects(0)
            .build()
            .into();
        Self {
            url: url.into(),
            schema,
            http,
        }
    }

    /// Send one request by field number. Unlisted fields are refused before any I/O.
    pub fn call(&self, field: u32, body: &[u8]) -> Reply {
        if !field::ALLOWED.contains(&field) {
            return Err(DeviceError::Refused(field));
        }
        let mut reply = self
            .http
            .post(&self.url)
            .header("Content-Type", "application/grpc-web+proto")
            .header("X-Grpc-Web", "1")
            .send(&grpc_web::encode_frame(&encode_request(field, body))[..])
            .map_err(|error| DeviceError::Unreachable(error.to_string()))?;
        let bytes = reply
            .body_mut()
            .read_to_vec()
            .map_err(|error| DeviceError::Unreachable(error.to_string()))?;
        let header = |name: &str| {
            reply
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let message = grpc_web::decode_reply(reply.status().as_u16(), header, &bytes)?;
        self.schema
            .decode_response(&message)
            .map_err(|error| DeviceError::Unreadable(error.to_string()))
    }

    fn read(&self, field: u32, path: &[&str]) -> Reply {
        Ok(pick(self.call(field, &[])?, path, json!({})))
    }

    fn act(&self, field: u32, body: &[u8]) -> Result<(), DeviceError> {
        self.call(field, body).map(drop)
    }

    pub fn status(&self) -> Reply {
        self.read(field::GET_STATUS, &["dishGetStatus"])
    }
    pub fn router_status(&self) -> Reply {
        self.read(field::GET_STATUS, &["wifiGetStatus"])
    }
    pub fn history(&self) -> Reply {
        self.read(field::GET_HISTORY, &["dishGetHistory"])
    }
    /// The router's event log: the same request, answered by the router.
    pub fn wifi_history(&self) -> Reply {
        self.read(field::GET_HISTORY, &["wifiGetHistory"])
    }
    pub fn device_info(&self) -> Reply {
        self.read(field::GET_DEVICE_INFO, &["getDeviceInfo", "deviceInfo"])
    }
    pub fn obstruction_map(&self) -> Reply {
        self.read(field::DISH_GET_OBSTRUCTION_MAP, &["dishGetObstructionMap"])
    }
    /// Refused with status 7 on consumer plans since the May 2026 firmware.
    pub fn location(&self) -> Reply {
        self.read(field::GET_LOCATION, &["getLocation"])
    }
    pub fn wifi_clients(&self) -> Reply {
        let reply = self.call(field::WIFI_GET_CLIENTS, &[])?;
        Ok(pick(reply, &["wifiGetClients", "clients"], json!([])))
    }
    pub fn radio_stats(&self) -> Reply {
        self.read(field::GET_RADIO_STATS, &["getRadioStats"])
    }
    pub fn dish_config(&self) -> Reply {
        self.read(field::DISH_GET_CONFIG, &["dishGetConfig", "dishConfig"])
    }
    pub fn diagnostics(&self) -> Reply {
        self.read(field::GET_DIAGNOSTICS, &["dishGetDiagnostics"])
    }
    pub fn wifi_config(&self) -> Reply {
        self.read(field::WIFI_GET_CONFIG, &["wifiGetConfig", "wifiConfig"])
    }

    pub fn reboot(&self) -> Result<(), DeviceError> {
        self.act(field::REBOOT, &[])
    }
    pub fn factory_reset(&self) -> Result<(), DeviceError> {
        self.act(field::FACTORY_RESET, &[])
    }
    /// The dish answers the generic factory reset with Unimplemented.
    pub fn dish_factory_reset(&self) -> Result<(), DeviceError> {
        self.act(field::DISH_FACTORY_RESET, FLAG_ONE)
    }
    pub fn stow(&self, unstow: bool) -> Result<(), DeviceError> {
        self.act(field::DISH_STOW, if unstow { FLAG_ONE } else { &[] })
    }
    pub fn clear_obstruction_map(&self) -> Result<(), DeviceError> {
        self.act(field::DISH_CLEAR_OBSTRUCTION_MAP, &[])
    }
}
