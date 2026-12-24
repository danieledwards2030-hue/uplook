//! MCP over HTTP, for agents that only take a web address. It listens on this machine
//! alone, for a Cloudflare Tunnel to reach, and answers only requests that carry
//! Cloudflare Access's signature for this very application.

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use rmcp::ServerHandler;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

const TOKEN: &str = "cf-access-jwt-assertion";
/// Cloudflare changes its keys every few weeks and retires old ones.
const KEYS_FOR: Duration = Duration::from_secs(3600);
/// So that made-up key names cannot make this fetch without end.
const REFETCH_AFTER: Duration = Duration::from_secs(30);

pub struct Options {
    host: String,
    team: String,
    aud: String,
    port: u16,
}

fn is_name(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

impl Options {
    pub fn read(args: &[&str]) -> Result<Self, String> {
        let of = |name: &str| {
            let at = args.iter().position(|arg| *arg == name)?;
            args.get(at + 1).map(|value| (*value).to_owned())
        };
        let need = |name: &str| of(name).ok_or(format!("{name} is missing"));
        let team = need("--team")?;
        let team = team.trim_end_matches(".cloudflareaccess.com").to_owned();
        let options = Self {
            host: need("--host")?,
            team,
            aud: need("--aud")?,
            port: of("--port")
                .map_or(Ok(8788), |port| port.parse())
                .map_err(|_| "--port is not a port")?,
        };
        if !is_name(&options.host) || !is_name(&options.team) || options.team.contains('.') {
            return Err(
                "--host is a name like starlink.example.com, and --team is the part before \
                .cloudflareaccess.com. Neither takes https:// or a path."
                    .into(),
            );
        }
        if options.aud.len() != 64 || !options.aud.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("--aud is the Access application's 64-character AUD tag.".into());
        }
        Ok(options)
    }
}

struct Keys {
    set: JwkSet,
    fetched: Option<Instant>,
}

struct Gate {
    keys_url: String,
    issuer: String,
    aud: String,
    http: ureq::Agent,
    keys: Mutex<Keys>,
}

impl Gate {
    fn new(options: &Options) -> Self {
        let issuer = format!("https://{}.cloudflareaccess.com", options.team);
        let keys_url = match std::env::var("STARLINK_MCP_STAND_IN_PORT") {
            Ok(port) => format!("http://127.0.0.1:{port}/certs"),
            Err(_) => format!("{issuer}/cdn-cgi/access/certs"),
        };
        let tls = TlsConfig::builder()
            .provider(TlsProvider::NativeTls)
            .root_certs(RootCerts::PlatformVerifier)
            .build();
        let http = ureq::Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(Duration::from_secs(10)))
            .max_redirects(0)
            .build()
            .into();
        let keys = Mutex::new(Keys {
            set: JwkSet { keys: Vec::new() },
            fetched: None,
        });
        Self {
            keys_url,
            issuer,
            aud: options.aud.clone(),
            http,
            keys,
        }
    }

    /// Whether Cloudflare Access signed this, for this application, and it is in date.
    fn check(&self, token: &str) -> Result<(), &'static str> {
        let id = decode_header(token)
            .ok()
            .and_then(|header| header.kid)
            .ok_or("unreadable token")?;
        let key = {
            let mut keys = self.keys.lock().map_err(|_| "internal error")?;
            let age = keys.fetched.map(|at| at.elapsed());
            let unknown = keys.set.find(&id).is_none();
            if age.is_none_or(|age| age > KEYS_FOR || (unknown && age > REFETCH_AFTER)) {
                let reply = self.http.get(&self.keys_url).call();
                let set = reply
                    .ok()
                    .and_then(|mut reply| reply.body_mut().read_json().ok());
                keys.set = set.ok_or("could not fetch Cloudflare's keys")?;
                keys.fetched = Some(Instant::now());
            }
            let key = keys.set.find(&id).ok_or("signed with an unknown key")?;
            DecodingKey::from_jwk(key).map_err(|_| "unusable key")?
        };
        let mut rules = Validation::new(Algorithm::RS256);
        rules.set_audience(&[&self.aud]);
        rules.set_issuer(&[&self.issuer]);
        rules.set_required_spec_claims(&["exp", "aud", "iss"]);
        rules.validate_nbf = true;
        decode::<serde_json::Value>(token, &key, &rules)
            .map(drop)
            .map_err(|_| "token not valid here")
    }
}

async fn admit(State(gate): State<Arc<Gate>>, request: Request, next: Next) -> Response {
    let token = request
        .headers()
        .get(TOKEN)
        .and_then(|value| value.to_str().ok());
    let token = token.map(str::to_owned);
    let checked = match token {
        None => Err("no Cloudflare Access token: is Access turned on for this address?"),
        Some(token) => tokio::task::spawn_blocking(move || gate.check(&token))
            .await
            .unwrap_or(Err("internal error")),
    };
    match checked {
        Ok(()) => next.run(request).await,
        Err(why) => {
            // For the owner's log. The caller learns only that it was refused.
            eprintln!("refused a request: {why}");
            StatusCode::FORBIDDEN.into_response()
        }
    }
}

pub async fn serve<S: ServerHandler>(
    options: Options,
    server: impl Fn() -> S + Send + Sync + 'static,
) -> Result<(), String> {
    let config = StreamableHttpServerConfig::default()
        .with_allowed_hosts([options.host.clone()])
        // Every request stands alone, so a restart loses nobody's session.
        .with_legacy_session_mode(false)
        .with_json_response(true);
    let mcp = StreamableHttpService::new(
        move || Ok(server()),
        Arc::new(LocalSessionManager::default()),
        config,
    );
    let gate = Arc::new(Gate::new(&options));
    let routes = axum::Router::new()
        .route_service("/mcp", mcp)
        .layer(middleware::from_fn_with_state(gate, admit));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", options.port));
    let listener = listener
        .await
        .map_err(|e| format!("port {}: {e}", options.port))?;
    println!(
        "Serving https://{}/mcp from 127.0.0.1:{}, behind Cloudflare Access.",
        options.host, options.port
    );
    axum::serve(listener, routes)
        .await
        .map_err(|e| e.to_string())
}
