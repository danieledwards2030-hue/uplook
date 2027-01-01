use crate::{Session, Vault};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uplook_device::{GrpcWebError, Schema, grpc_web};
use ureq::http::Response;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

const AUTH_URL: &str = "https://api.starlink.com/auth-rp/auth/user";
const API_URL: &str = "https://starlink.com/api";
/// The access token is short-lived. Mint one at most this often.
const TOKEN_FOR: Duration = Duration::from_secs(60);
const TIMEOUT: Duration = Duration::from_secs(20);
const RETRY_AFTER: Duration = Duration::from_millis(700);
/// One hostname is several edges, and a bad one resets the connection.
const ATTEMPTS: usize = 3;
/// An old account can hold many. Each costs a request.
const MOST_LINES: usize = 5;
/// Maximum allowed device display name length (Unicode characters).
pub const MAX_DEVICE_NAME_CHARS: usize = 64;
/// Allowed Starlink software update window start hours (`swupdateRebootHour`).
pub const UPDATE_WINDOW_HOURS: [u32; 4] = [3, 9, 15, 21];

/// Dish snow melt mode (`SpaceX.API.Device.DishConfig.SnowMeltMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnowMeltMode {
    Auto,
    AlwaysOn,
    AlwaysOff,
}

impl SnowMeltMode {
    pub fn as_proto_str(self) -> &'static str {
        match self {
            Self::Auto => "AUTO",
            Self::AlwaysOn => "ALWAYS_ON",
            Self::AlwaysOff => "ALWAYS_OFF",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Automatic",
            Self::AlwaysOn => "Always on",
            Self::AlwaysOff => "Off",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CloudError {
    /// The login has ended or never took. Sign in again.
    SignedOut,
    /// The device answered, or the relay did for it, with a failure.
    Device(GrpcWebError),
    Http {
        step: &'static str,
        status: u16,
    },
    Unreachable(String),
    Unreadable(&'static str),
    /// Rejected before anything was sent to Starlink (e.g. invalid input or encoding error).
    Rejected(&'static str),
}

impl std::fmt::Display for CloudError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SignedOut => write!(f, "Starlink did not accept the login"),
            Self::Device(error) => {
                write!(
                    f,
                    "refused with status {}: {}",
                    error.grpc_status, error.message
                )
            }
            Self::Http { step, status } => write!(f, "{step}: HTTP {status}"),
            Self::Unreachable(why) => write!(f, "could not reach Starlink: {why}"),
            Self::Unreadable(step) => write!(f, "{step}: unreadable reply"),
            Self::Rejected(why) => write!(f, "{why}"),
        }
    }
}
impl std::error::Error for CloudError {}

impl CloudError {
    /// Nothing is wrong with what was asked. Asking later may work.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Unreachable(_) | Self::Unreadable(_) => true,
            Self::Http { status, .. } => (500..=599).contains(status),
            Self::Device(device) => {
                device.grpc_status == 14.0
                    || device.grpc_status == 4.0
                    || matches!(device.http_status, Some(500..=599))
            }
            Self::SignedOut | Self::Rejected(_) => false,
        }
    }
}

/// What may be asked of a device through the account. Reads only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Read {
    DishStatus,
    DishHistory,
    ObstructionMap,
    SpeedTestStatus,
    RouterStatus,
    RouterClients,
    RouterRadios,
    RouterHistory,
}

impl Read {
    /// The request's name, and where its answer sits in the reply.
    fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::DishStatus => ("getStatus", "dishGetStatus"),
            Self::DishHistory => ("getHistory", "dishGetHistory"),
            Self::ObstructionMap => ("dishGetObstructionMap", "dishGetObstructionMap"),
            Self::SpeedTestStatus => ("getSpeedtestStatus", "getSpeedtestStatus"),
            Self::RouterStatus => ("getStatus", "wifiGetStatus"),
            Self::RouterClients => ("wifiGetClients", "wifiGetClients"),
            Self::RouterRadios => ("getRadioStats", "getRadioStats"),
            Self::RouterHistory => ("getHistory", "wifiGetHistory"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Dish,
    Router,
}

/// One row of the account's telemetry feed.
#[derive(Clone)]
pub struct Device {
    pub kind: DeviceKind,
    pub id: String,
    pub reported_ms: f64,
    pub values: Vec<(String, Value)>,
}

impl Device {
    pub fn get(&self, column: &str) -> Option<&Value> {
        self.values
            .iter()
            .find(|(name, _)| name == column)
            .map(|(_, value)| value)
    }
}

/// Holds where the user lives, among other things. Show those only when asked to.
#[derive(Clone, Default)]
pub struct ServiceLine {
    pub plan: Value,
    pub usage: Value,
}

impl ServiceLine {
    /// Whether this is the plan the dish with this id is on.
    pub fn serves(&self, dish: &str) -> bool {
        let terminals = self.plan["userTerminals"].as_array();
        let id = dish.strip_prefix("ut").unwrap_or(dish);
        terminals
            .into_iter()
            .flatten()
            .any(|terminal| terminal["userTerminalId"] == id)
    }

    /// The nickname the user gave this dish or its service line in Starlink, if any.
    pub fn dish_name(&self, dish: &str) -> Option<String> {
        let non_empty = |v: &Value| {
            v.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let id = dish.strip_prefix("ut").unwrap_or(dish);
        let terminal_name = self.plan["userTerminals"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|terminal| terminal["userTerminalId"] == id)
            .and_then(|terminal| {
                non_empty(&terminal["nickname"]).or_else(|| non_empty(&terminal["name"]))
            });
        terminal_name
            .or_else(|| non_empty(&self.plan["nickname"]))
            .or_else(|| non_empty(&self.plan["displayName"]))
    }
}

type Reply = Response<ureq::Body>;

pub struct Account {
    session: Session,
    /// Where the login is kept, for every process that uses it.
    vault: Option<Vault>,
    /// The old login the vault still holds because a newer one could not be saved there.
    outdated: Option<Session>,
    minted: Option<Instant>,
    schema: Schema,
    http: ureq::Agent,
    auth_url: String,
    api_url: String,
}

impl Account {
    pub fn new(session: Session) -> Self {
        Self::at(session, AUTH_URL.into(), API_URL.into())
    }

    /// Against a stand-in on this machine. Any other host is refused, because the
    /// session goes wherever this points.
    pub fn against_local(session: Session, port: u16) -> Self {
        let base = format!("http://127.0.0.1:{port}");
        Self::at(
            session,
            format!("{base}/auth-rp/auth/user"),
            format!("{base}/api"),
        )
    }

    fn at(session: Session, auth_url: String, api_url: String) -> Self {
        // The operating system's own TLS and trusted certificates.
        let tls = TlsConfig::builder()
            .provider(TlsProvider::NativeTls)
            .root_certs(RootCerts::PlatformVerifier)
            .build();
        let http = ureq::Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            // Following one could carry the login to another host.
            .max_redirects(0)
            .max_redirects_will_error(false)
            .user_agent("desktop-client")
            .build()
            .into();
        Self {
            session,
            vault: None,
            outdated: None,
            minted: None,
            schema: Schema::bundled(),
            http,
            auth_url,
            api_url,
        }
    }

    /// Share the login with other processes through the vault. Starlink may replace it
    /// on any refresh, so only one may refresh at a time and the rest take the result.
    pub fn sharing(mut self, vault: Option<Vault>) -> Self {
        self.vault = vault;
        self
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    fn mint(&mut self, force: bool) -> Result<(), CloudError> {
        if !force && self.minted.is_some_and(|at| at.elapsed() < TOKEN_FOR) {
            return Ok(());
        }
        // Held to the end, so that nobody else refreshes meanwhile.
        let _turn = match &self.vault {
            None => None,
            Some(vault) => {
                let turn = vault.take_turn().map_err(CloudError::Unreachable)?;
                // Gone means signed out, here or by another process.
                // Unreadable is not gone: the keychain can be locked for a moment.
                let kept = vault.load().map_err(CloudError::Unreachable)?;
                let kept = kept.ok_or(CloudError::SignedOut)?;
                if self.outdated.as_ref() == Some(&kept) {
                    if vault.save(&self.session).is_ok() {
                        self.outdated = None;
                    }
                } else if kept != self.session {
                    self.outdated = None;
                    self.session = kept;
                    if vault.age().is_some_and(|age| age < TOKEN_FOR) {
                        self.minted = Some(Instant::now());
                        return Ok(());
                    }
                }
                Some(turn)
            }
        };
        let request = || {
            let mut cookie = self.session.header();
            let req = self.http.get(&self.auth_url).header("cookie", &cookie);
            crate::session::wipe_string(&mut cookie);
            req
        };
        let reply = retrying(|| request().call())?;
        // This is where Starlink says so with a 403.
        if reply.status().as_u16() == 403 {
            return Err(CloudError::SignedOut);
        }
        accepted("refreshing the login", &reply)?;
        let lines = reply.headers().get_all("set-cookie").iter();
        let lines: Vec<_> = lines
            .filter_map(|v| v.to_str().ok().map(str::to_owned))
            .collect();
        let before = self.session.clone();
        self.session
            .merge(lines.iter().map(String::as_str), chrono::Utc::now());
        self.minted = Some(Instant::now());
        // Not kept is not lost: this process still holds it, and saves it next time.
        if let Some(vault) = &self.vault {
            if vault.save(&self.session).is_ok() {
                self.outdated = None;
            } else if self.outdated.is_none() && before != self.session {
                self.outdated = Some(before);
            }
        }
        Ok(())
    }

    /// Run with a valid token. A login that has only just been made, or a token that
    /// ages out on the way, misses once: wait, mint another, and try once more.
    fn signed_in<T>(
        &mut self,
        run: impl Fn(&Self) -> Result<T, CloudError>,
    ) -> Result<T, CloudError> {
        let first = self.mint(false).and_then(|()| run(self));
        // Elsewhere a 403 may be an old token, or only that page being refused. If it stays
        // after a refresh that worked, the login is fine.
        if !matches!(
            first,
            Err(CloudError::SignedOut | CloudError::Http { status: 403, .. })
        ) {
            return first;
        }
        std::thread::sleep(RETRY_AFTER);
        self.mint(true)?;
        run(self)
    }

    fn json(
        &self,
        step: &'static str,
        reply: Result<Reply, CloudError>,
    ) -> Result<Value, CloudError> {
        let mut reply = reply?;
        accepted(step, &reply)?;
        reply
            .body_mut()
            .read_json()
            .map_err(|_| CloudError::Unreadable(step))
    }

    fn get(&self, step: &'static str, path: &str) -> Result<Value, CloudError> {
        let call = || {
            let request = self.http.get(format!("{}{path}", self.api_url));
            let mut cookie = self.session.header();
            let request = request.header("cookie", &cookie);
            crate::session::wipe_string(&mut cookie);
            request.header("accept", "application/json").call()
        };
        self.json(step, retrying(call))
    }

    /// The account's service lines, as (account number, line number).
    fn lines(&self) -> Result<Vec<(String, String)>, CloudError> {
        let step = "finding the account";
        let path = "/webagg/v2/accounts/service-lines?limit=100&page=0&isConverting=false\
            &serviceAddressId=&onlyActive=false&searchString=&onlyNoUts=false";
        let reply = self.get(step, path)?;
        let rows = reply["content"]["results"].as_array().into_iter().flatten();
        let text = |row: &Value, key: &str| Some(row[key].as_str()?.to_owned());
        let lines: Vec<_> = rows
            .filter_map(|row| {
                Some((
                    text(row, "accountReferenceId")?,
                    text(row, "serviceLineNumber").unwrap_or_default(),
                ))
            })
            .collect();
        if lines.is_empty() {
            Err(CloudError::Unreadable(step))
        } else {
            Ok(lines)
        }
    }

    /// The account's cached telemetry, one row per device.
    pub fn devices(&mut self) -> Result<Vec<Device>, CloudError> {
        self.signed_in(|account| {
            let number = &account.lines()?[0].0;
            let post = || {
                let url = format!("{}/device-data/cache/v1/telemetry", account.api_url);
                let mut cookie = account.session.header();
                let request = account.http.post(url).header("cookie", &cookie);
                crate::session::wipe_string(&mut cookie);
                request
                    .header("accept", "application/json")
                    .send_json(json!({ "accountNumber": number }))
            };
            Ok(devices_from(
                &account.json("reading telemetry", retrying(post))?,
            ))
        })
    }

    /// Every service line's plan and its data use by billing cycle, as Starlink sends
    /// them. One that could not be read is null.
    pub fn service_lines(&mut self) -> Result<Vec<ServiceLine>, CloudError> {
        self.signed_in(|account| {
            let lines = account.lines()?;
            let lines = lines
                .iter()
                .filter(|(_, line)| !line.is_empty())
                .take(MOST_LINES);
            let content = |step, path: &str| match account.get(step, path) {
                Ok(mut reply) => Ok(reply["content"].take()),
                Err(CloudError::SignedOut) => Err(CloudError::SignedOut),
                Err(_) => Ok(Value::Null),
            };
            let safe_segment = |s: &str| {
                !s.is_empty()
                    && !s.contains("..")
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            };
            let read = lines.map(|(number, line)| {
                if !safe_segment(number) || !safe_segment(line) {
                    return Err(CloudError::Rejected("invalid service line identifier"));
                }
                Ok(ServiceLine {
                    plan: content(
                        "reading the plan",
                        &format!("/webagg/v2/accounts/service-line/{line}"),
                    )?,
                    usage: content(
                        "reading data use",
                        &format!(
                            "/telemetryagg/v1/data-usage/account/{number}/service-line/{line}/annotated"
                        ),
                    )?,
                })
            });
            read.collect()
        })
    }

    pub fn read(&mut self, target: &str, what: Read) -> Result<Value, CloudError> {
        let (request, answer) = what.names();
        let mut reply =
            self.signed_in(|account| retry_unreachable(|| account.relay(target, request)))?;
        Ok(reply[answer].take())
    }

    /// Have the router measure the line against the internet. Sent at most once: a
    /// lost reply must not start a second test.
    pub fn start_speed_test(&mut self, router: &str) -> Result<(), CloudError> {
        self.mint(true)?;
        self.relay(router, "startSpeedtest").map(drop)
    }

    /// Read the router's saved configuration (`wifiGetConfig`). Approved only immediately
    /// before and once after a user- or rule-initiated pause/unpause or rename.
    pub fn router_config(&mut self, router: &str) -> Result<Value, CloudError> {
        let mut reply =
            self.signed_in(|account| retry_unreachable(|| account.relay(router, "wifiGetConfig")))?;
        Ok(reply["wifiGetConfig"]["wifiConfig"].take())
    }

    /// Pause or unpause one device on the router via `wifiSetConfig`.
    /// Sent at most once (never retried automatically). Preserves every other device's entry
    /// from `config`, which must have been freshly read immediately before calling.
    pub fn set_device_paused(
        &mut self,
        router: &str,
        config: &Value,
        client_id: u64,
        paused: bool,
        live: &Value,
    ) -> Result<Value, CloudError> {
        let body = uplook_core::router_config::build_router_pause_request(
            router, config, client_id, paused, live,
        )
        .map_err(|_| CloudError::Unreadable("device pause request"))?;
        self.mint(false)?;
        let mut reply = self.relay_json(&body)?;
        Ok(reply["wifiSetConfig"]["updatedWifiConfig"].take())
    }

    /// Rename one device on the router via `wifiSetConfig`.
    /// Sent at most once (never retried automatically). Preserves every other device's entry
    /// from `config`, which must have been freshly read immediately before calling.
    pub fn rename_device(
        &mut self,
        router: &str,
        config: &Value,
        client_id: u64,
        given_name: &str,
        live: &Value,
    ) -> Result<Value, CloudError> {
        let trimmed = given_name.trim();
        if trimmed.chars().count() > MAX_DEVICE_NAME_CHARS {
            return Err(CloudError::Unreadable("device name exceeds 64 characters"));
        }
        let body = uplook_core::router_config::build_router_rename_request(
            router, config, client_id, trimmed, live,
        )
        .map_err(|_| CloudError::Unreadable("device rename request"))?;
        self.mint(false)?;
        let mut reply = self.relay_json(&body)?;
        Ok(reply["wifiSetConfig"]["updatedWifiConfig"].take())
    }

    /// Read the dish's current configuration (`dishGetConfig`). Approved only when the
    /// user opens Dish settings and once after a dish settings change.
    pub fn dish_config(&mut self, dish: &str) -> Result<Value, CloudError> {
        let mut reply =
            self.signed_in(|account| retry_unreachable(|| account.relay(dish, "dishGetConfig")))?;
        Ok(reply["dishGetConfig"]["dishConfig"].take())
    }

    /// Set the dish's snow melt mode via `dishSetConfig`. Sends only `snowMeltMode` and
    /// `applySnowMeltMode: true`. Sent at most once (never retried automatically).
    pub fn set_snow_melt_mode(
        &mut self,
        dish: &str,
        mode: SnowMeltMode,
    ) -> Result<Value, CloudError> {
        let body = json!({
            "targetId": dish,
            "dishSetConfig": {
                "dishConfig": {
                    "snowMeltMode": mode.as_proto_str(),
                    "applySnowMeltMode": true,
                }
            }
        });
        self.mint(false)?;
        let mut reply = self.relay_json(&body)?;
        Ok(reply["dishSetConfig"]["updatedDishConfig"].take())
    }

    /// Change one or more sleep schedule fields via `dishSetConfig`. Sends only the
    /// fields being changed with their `apply*` flags. Validates start (0..=1439 UTC
    /// minutes) and duration (1..=1440 minutes). Sent at most once (never retried).
    pub fn set_sleep_schedule_changes(
        &mut self,
        dish: &str,
        enabled: Option<bool>,
        start_utc_minutes: Option<u32>,
        duration_minutes: Option<u32>,
    ) -> Result<Value, CloudError> {
        if enabled.is_none() && start_utc_minutes.is_none() && duration_minutes.is_none() {
            return Err(CloudError::Unreadable("no sleep schedule field to change"));
        }
        let mut cfg = serde_json::Map::new();
        if let Some(on) = enabled {
            cfg.insert("powerSaveMode".into(), json!(on));
            cfg.insert("applyPowerSaveMode".into(), json!(true));
        }
        if let Some(start) = start_utc_minutes {
            if start >= 1440 {
                return Err(CloudError::Unreadable(
                    "sleep start must be 0..=1439 UTC minutes",
                ));
            }
            cfg.insert("powerSaveStartMinutes".into(), json!(start));
            cfg.insert("applyPowerSaveStartMinutes".into(), json!(true));
        }
        if let Some(duration) = duration_minutes {
            if !(1..=1440).contains(&duration) {
                return Err(CloudError::Unreadable(
                    "sleep duration must be 1..=1440 minutes",
                ));
            }
            cfg.insert("powerSaveDurationMinutes".into(), json!(duration));
            cfg.insert("applyPowerSaveDurationMinutes".into(), json!(true));
        }
        let body = json!({
            "targetId": dish,
            "dishSetConfig": {
                "dishConfig": Value::Object(cfg),
            }
        });
        self.mint(false)?;
        let mut reply = self.relay_json(&body)?;
        Ok(reply["dishSetConfig"]["updatedDishConfig"].take())
    }

    /// Set the dish's software update window (`swupdateRebootHour`) via `dishSetConfig`.
    /// Only values 3, 9, 15, and 21 are accepted. Sent at most once (never retried).
    pub fn set_update_window(&mut self, dish: &str, hour: u32) -> Result<Value, CloudError> {
        if !UPDATE_WINDOW_HOURS.contains(&hour) {
            return Err(CloudError::Unreadable(
                "update window hour must be 3, 9, 15, or 21",
            ));
        }
        let body = json!({
            "targetId": dish,
            "dishSetConfig": {
                "dishConfig": {
                    "swupdateRebootHour": hour,
                    "applySwupdateRebootHour": true,
                }
            }
        });
        self.mint(false)?;
        let mut reply = self.relay_json(&body)?;
        Ok(reply["dishSetConfig"]["updatedDishConfig"].take())
    }

    /// Defer or resume automatic software updates for 3 days via `dishSetConfig`.
    /// Sends only `swupdateThreeDayDeferralEnabled` and its apply flag. Sent at most once.
    pub fn set_update_deferral(&mut self, dish: &str, enabled: bool) -> Result<Value, CloudError> {
        let body = json!({
            "targetId": dish,
            "dishSetConfig": {
                "dishConfig": {
                    "swupdateThreeDayDeferralEnabled": enabled,
                    "applySwupdateThreeDayDeferralEnabled": true,
                }
            }
        });
        self.mint(false)?;
        let mut reply = self.relay_json(&body)?;
        Ok(reply["dishSetConfig"]["updatedDishConfig"].take())
    }

    /// Reboot the selected dish (`reboot`, field 1001). Sent at most once (never retried).
    /// Unproven through the Starlink account; Starlink may refuse it.
    pub fn reboot_dish(&mut self, dish: &str) -> Result<Value, CloudError> {
        if dish.trim().is_empty() {
            return Err(CloudError::Unreadable("missing dish target"));
        }
        let body = json!({ "targetId": dish, "reboot": {} });
        self.mint(false)?;
        let mut reply = self.relay_json(&body)?;
        Ok(reply["reboot"].take())
    }

    /// Reboot the selected dish's main router (`reboot`, field 1001). Sent at most once
    /// (never retried). Callers must hold `router-write.lock`.
    pub fn reboot_router(&mut self, router: &str) -> Result<Value, CloudError> {
        if router.trim().is_empty() {
            return Err(CloudError::Unreadable("missing router target"));
        }
        let body = json!({ "targetId": router, "reboot": {} });
        self.mint(false)?;
        let mut reply = self.relay_json(&body)?;
        Ok(reply["reboot"].take())
    }

    /// Clear the dish's obstruction map (`dishClearObstructionMap`, field 2017).
    /// Sent at most once (never retried). Unproven through the Starlink account.
    pub fn clear_obstruction_map(&mut self, dish: &str) -> Result<Value, CloudError> {
        if dish.trim().is_empty() {
            return Err(CloudError::Unreadable("missing dish target"));
        }
        let body = json!({ "targetId": dish, "dishClearObstructionMap": {} });
        self.mint(false)?;
        let mut reply = self.relay_json(&body)?;
        Ok(reply["dishClearObstructionMap"].take())
    }

    /// Rename one mesh node on the selected dish's main router via `wifiSetConfig`.
    /// Reuses `mesh_name_refusal` and `build_mesh_configs` from `uplook-core` so every
    /// other node is sent back unchanged (with `incarnation` stripped). Sent at most once.
    pub fn rename_mesh_node(
        &mut self,
        router: &str,
        mesh_configs: &serde_json::Map<String, Value>,
        node_id: &str,
        display_name: &str,
    ) -> Result<Value, CloudError> {
        let trimmed = display_name.trim();
        if let Some(refusal) = uplook_core::router_config::mesh_name_refusal(trimmed) {
            return Err(CloudError::Unreadable(match refusal {
                "errors.meshNameEmpty" => "mesh node name cannot be empty",
                _ => "invalid mesh node name",
            }));
        }
        let body = uplook_core::router_config::build_router_config_request(
            router,
            &uplook_core::router_config::RouterConfigUpdate::MeshName {
                device_id: node_id.to_owned(),
                display_name: trimmed.to_owned(),
            },
            &uplook_core::router_config::RouterConfigContext {
                networks: Vec::new(),
                mesh_configs: mesh_configs.clone(),
            },
        )
        .map_err(|_| CloudError::Rejected("mesh node rename request could not be built"))?;
        self.mint(false)?;
        let mut reply = self.relay_json(&body)?;
        Ok(reply["wifiSetConfig"]["updatedWifiConfig"].take())
    }

    /// Set custom DNS nameservers (up to 4 valid IP addresses) or turn custom DNS off
    /// (empty list for Automatic / Starlink DNS) via `wifiSetConfig`. Sends only
    /// `nameservers` and `applyNameservers: true`. Sent at most once.
    pub fn set_custom_dns(
        &mut self,
        router: &str,
        nameservers: &[String],
    ) -> Result<Value, CloudError> {
        let body = uplook_core::router_config::build_router_config_request(
            router,
            &uplook_core::router_config::RouterConfigUpdate::CustomDns {
                nameservers: nameservers.to_vec(),
            },
            &uplook_core::router_config::RouterConfigContext::default(),
        )
        .map_err(|_| CloudError::Rejected("invalid DNS server address"))?;
        self.mint(false)?;
        let mut reply = self.relay_json(&body)?;
        Ok(reply["wifiSetConfig"]["updatedWifiConfig"].take())
    }

    /// Replace the router's WiFi networks list via `wifiSetConfig`, validated by
    /// `build_networks_write` in `uplook-core`. Sends only `networks` and `applyNetworks: true`.
    /// Sent at most once (never retried automatically). Never logs or persists passwords.
    pub fn set_wifi_networks(
        &mut self,
        router: &str,
        current_networks: &[Value],
        update: &Value,
    ) -> Result<Value, CloudError> {
        let body = uplook_core::router_config::build_router_config_request(
            router,
            &uplook_core::router_config::RouterConfigUpdate::Networks(update.clone()),
            &uplook_core::router_config::RouterConfigContext {
                networks: current_networks.to_vec(),
                mesh_configs: serde_json::Map::new(),
            },
        )
        .map_err(|_| CloudError::Rejected("WiFi network change could not be built"))?;
        self.mint(false)?;
        let mut reply = self.relay_json(&body)?;
        Ok(reply["wifiSetConfig"]["updatedWifiConfig"].take())
    }

    /// Turn router bypass mode on or off via `wifiSetConfig`. Sends only `bypassMode` and
    /// `applyBypassMode: true`. Sent at most once (never retried automatically).
    pub fn set_bypass_mode(&mut self, router: &str, enabled: bool) -> Result<Value, CloudError> {
        let body = uplook_core::router_config::build_router_config_request(
            router,
            &uplook_core::router_config::RouterConfigUpdate::Bypass { enabled },
            &uplook_core::router_config::RouterConfigContext::default(),
        )
        .map_err(|_| CloudError::Rejected("bypass mode request could not be built"))?;
        self.mint(false)?;
        let mut reply = self.relay_json(&body)?;
        Ok(reply["wifiSetConfig"]["updatedWifiConfig"].take())
    }

    /// Ensure a fresh auth token exists before sending a user-initiated write so we can
    /// tell whether a login expiry happened before anything was sent.
    pub fn ensure_signed_in(&mut self) -> Result<(), CloudError> {
        self.mint(false)
    }

    fn relay(&self, target: &str, request: &str) -> Result<Value, CloudError> {
        let body = json!({ "targetId": target, request: {} });
        self.relay_json(&body)
    }

    fn relay_json(&self, body: &Value) -> Result<Value, CloudError> {
        let mut message = self
            .schema
            .encode_request(body)
            .map_err(|_| CloudError::Rejected("the request could not be encoded"))?;
        let mut frame = grpc_web::encode_frame(&message);
        crate::session::wipe_bytes(&mut message);
        let url = format!("{}/SpaceX.API.Device.Device/Handle", self.api_url);
        let mut cookie = self.session.header();
        let send_res = self
            .http
            .post(url)
            .header("cookie", &cookie)
            .header("Content-Type", "application/grpc-web+proto")
            .header("X-Grpc-Web", "1")
            .send(&frame[..]);
        crate::session::wipe_string(&mut cookie);
        crate::session::wipe_bytes(&mut frame);
        let mut reply = send_res.map_err(unreachable)?;
        let bytes = reply.body_mut().read_to_vec().map_err(unreachable)?;
        let header = |name: &str| {
            reply
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let message = grpc_web::decode_reply(reply.status().as_u16(), header, &bytes).map_err(
            // 16 is gRPC's "not signed in".
            |error| {
                if error.grpc_status == 16.0 {
                    CloudError::SignedOut
                } else {
                    CloudError::Device(error)
                }
            },
        )?;
        self.schema
            .decode_response(&message)
            .map_err(|_| CloudError::Unreadable("the device"))
    }
}

fn unreachable(error: ureq::Error) -> CloudError {
    CloudError::Unreachable(error.to_string())
}

fn retry_unreachable<T>(call: impl Fn() -> Result<T, CloudError>) -> Result<T, CloudError> {
    let mut last = call();
    for _ in 1..ATTEMPTS {
        if !matches!(last, Err(CloudError::Unreachable(_))) {
            break;
        }
        last = call();
    }
    last
}

fn retrying(call: impl Fn() -> Result<Reply, ureq::Error>) -> Result<Reply, CloudError> {
    retry_unreachable(|| call().map_err(unreachable))
}

fn accepted(step: &'static str, reply: &Reply) -> Result<(), CloudError> {
    match reply.status().as_u16() {
        200..=299 => Ok(()),
        401 => Err(CloudError::SignedOut),
        status => Err(CloudError::Http { step, status }),
    }
}

fn devices_from(telemetry: &Value) -> Vec<Device> {
    let data = &telemetry["data"];
    let rows = data["values"].as_array().into_iter().flatten();
    rows.filter_map(|row| {
        let kind = match row[0].as_str()? {
            "u" => DeviceKind::Dish,
            "r" => DeviceKind::Router,
            _ => return None,
        };
        let columns = data["columnNamesByDeviceType"][row[0].as_str()?].as_array()?;
        let values: Vec<_> = columns
            .iter()
            .zip(row.as_array()?)
            .filter_map(|(name, value)| Some((name.as_str()?.to_owned(), value.clone())))
            .collect();
        let mut device = Device {
            kind,
            id: String::new(),
            reported_ms: 0.0,
            values,
        };
        device.id = device
            .get("DeviceId")?
            .as_str()
            .filter(|id| !id.is_empty())?
            .to_owned();
        device.reported_ms = device.get("UtcTimestampNs").and_then(number).unwrap_or(0.0) / 1e6;
        Some(device)
    })
    .collect()
}

/// Numbers arrive as numbers or as text.
pub fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|n: &f64| n.is_finite())
}

/// Checks that a `wifiGetConfig` reply is safe to build a full `clientConfigs` write from.
pub fn router_config_is_complete(config: &Value) -> bool {
    let Some(obj) = config.as_object() else {
        return false;
    };
    match obj.get("clientConfigs") {
        None | Some(Value::Null) => true,
        Some(Value::Array(items)) => items.iter().all(|c| {
            c.is_object()
                && (c["clientId"].as_u64().is_some()
                    || c["macAddress"].as_str().is_some_and(|m| !m.is_empty()))
        }),
        Some(_) => false,
    }
}

/// The main router on a dish, as the dish's own status names it. An account may hold
/// several kits, and nothing in its list says which router goes with which dish.
pub fn main_router(status: &Value) -> Result<String, &'static str> {
    let routers = status["downstreamRouters"]
        .as_object()
        .into_iter()
        .flatten();
    let fresh_after = chrono::Utc::now().timestamp_millis() as f64 - 60_000.0;
    // Listing a router with no time is itself the dish's word that it is there.
    let fresh = routers.filter(|(_, entry)| {
        number(&entry["lastSeen"]).is_none_or(|ns| ns <= 0.0 || ns / 1e6 > fresh_after)
    });
    let fresh: Vec<_> = fresh.collect();
    if fresh.iter().any(|(_, entry)| entry["role"] == "BYPASSED") {
        return Err("This dish's Starlink router is in bypass mode.");
    }
    let main = fresh
        .iter()
        .find(|(_, entry)| entry["role"] == "CONTROLLER");
    let main = main.ok_or("This dish has named no main router of its own.")?;
    Ok(main.0.clone())
}

/// The bypassed router on a dish, when the dish's own status reports a fresh router
/// in `BYPASSED` role so Router settings can still read its config and turn bypass off.
pub fn bypassed_router(status: &Value) -> Option<String> {
    let routers = status["downstreamRouters"]
        .as_object()
        .into_iter()
        .flatten();
    let fresh_after = chrono::Utc::now().timestamp_millis() as f64 - 60_000.0;
    routers
        .filter(|(_, entry)| {
            number(&entry["lastSeen"]).is_none_or(|ns| ns <= 0.0 || ns / 1e6 > fresh_after)
        })
        .find(|(_, entry)| entry["role"] == "BYPASSED")
        .map(|(id, _)| id.clone())
}
