//! The Starlink sign-in window, as its own short-lived process: a web view and the
//! app's window each want to own the event loop, and only this one needs WebKit.
//!
//! The window closes itself once the durable session cookie exists, and the cookies
//! go to the parent as one JSON line on stdout. That line is a live credential: it
//! belongs on a pipe, so a terminal is refused. Exit code 1 means cancelled.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::io::{IsTerminal, Write};
use std::time::Duration;
use tao::event::{ElementState, Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::keyboard::Key;
use tao::window::WindowBuilder;
use wry::WebViewBuilder;

const LOGIN_URL: &str = "https://www.starlink.com/account";
/// Only a completed login carries it; earlier page loads have none.
const SESSION_COOKIE: &str = "Starlink.Com.Sso";
/// The rest of the login lands in the redirects just after the session cookie, so
/// the cookies must hold still for this many checks before they are taken.
const SETTLED: usize = 3;
const GIVE_UP_SETTLING: usize = 12;
const CHECK_EVERY: Duration = Duration::from_millis(700);

/// `https://www.starlink.com/account` → `www.starlink.com`.
fn raw_host_of(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let authority = rest.split(['/', '\\', '?', '#']).next().unwrap_or(rest);
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(after_open) = host_port.strip_prefix('[') {
        let Some((inside, tail)) = after_open.split_once(']') else {
            return String::new();
        };
        if !tail.is_empty() && !tail.starts_with(':') {
            return String::new();
        }
        inside
    } else {
        host_port.split(':').next().unwrap_or(host_port)
    };
    let lower = host.to_ascii_lowercase();
    let valid = !lower.is_empty()
        && (lower == "::1"
            || lower
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.'));
    if valid { lower } else { String::new() }
}

/// `https://www.starlink.com/account` → `starlink.com`.
fn site_of(url: &str) -> String {
    let raw = raw_host_of(url);
    if raw.is_empty() {
        return String::new();
    }
    raw.strip_prefix("www.").unwrap_or(&raw).to_owned()
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// The session spans subdomains, so a cookie counts anywhere under the site.
fn within(domain: &str, site: &str) -> bool {
    let domain = domain.trim_start_matches('.').to_ascii_lowercase();
    let site = site.to_ascii_lowercase();
    if domain.is_empty() || site.is_empty() {
        return false;
    }
    domain == site
        || domain
            .strip_suffix(&site)
            .is_some_and(|rest| rest.ends_with('.'))
}

const LINUX_SSO_DOMAINS: &[&str] = &[
    "starlink.com",
    "hcaptcha.com",
    "recaptcha.net",
    "google.com",
    "gstatic.com",
    "cloudflare.com",
    "arkoselabs.com",
    "funcaptcha.com",
    "datadome.co",
    "okta.com",
    "auth0.com",
    "microsoftonline.com",
];

fn navigation_allowed(target: &str, nav_site: &str, allow_local_http: bool) -> bool {
    let lower = target.to_ascii_lowercase();
    if lower == "about:blank" || lower == "about:srcdoc" || lower.starts_with("blob:") {
        return true;
    }
    let raw_host = raw_host_of(target);
    let host = site_of(target);
    if lower.starts_with("http://") {
        return allow_local_http && is_loopback_host(&raw_host) && within(&raw_host, nav_site);
    }
    if lower.starts_with("https://") {
        if host.is_empty() {
            return false;
        }
        // WebView2 fires NavigationStarting only for top-level navigations, so restrict
        // HTTPS strictly to the login site. WebKitGTK fires decide-policy for iframes too,
        // so allow known Starlink/SSO/CAPTCHA HTTPS domains while blocking arbitrary hosts.
        if cfg!(windows) {
            return within(&host, nav_site);
        }
        return within(&host, nav_site) || LINUX_SSO_DOMAINS.iter().any(|d| within(&host, d));
    }
    false
}

/// Time to look for the session cookie.
#[derive(Debug)]
struct Tick;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::io::stdout().is_terminal() {
        return Err("uplook-signin is started by Uplook and writes to a pipe".into());
    }
    // A stand-in page, so the hand-over can be tried without a Starlink account.
    let url = match std::env::var("UPLOOK_SIGNIN_URL") {
        Ok(override_url) => {
            let lower = override_url.to_ascii_lowercase();
            let valid_scheme = lower.starts_with("http://") || lower.starts_with("https://");
            let raw_host = raw_host_of(&override_url);
            if cfg!(not(debug_assertions)) && !(valid_scheme && is_loopback_host(&raw_host)) {
                return Err(
                    "UPLOOK_SIGNIN_URL must be a loopback address in release builds".into(),
                );
            }
            override_url
        }
        Err(_) => LOGIN_URL.into(),
    };
    let site = site_of(&url);
    let allow_local_http = url != LOGIN_URL && is_loopback_host(&raw_host_of(&url));
    let nav_site = site.clone();

    let event_loop = EventLoopBuilder::<Tick>::with_user_event().build();
    // `ControlFlow::WaitUntil` stalls on Linux once a cookie read has run, so the
    // checks are paced from outside the loop.
    let ticker = event_loop.create_proxy();
    std::thread::spawn(move || {
        while ticker.send_event(Tick).is_ok() {
            std::thread::sleep(CHECK_EVERY);
        }
    });
    let window = WindowBuilder::new()
        .with_title("Sign in to Starlink")
        .with_inner_size(tao::dpi::LogicalSize::new(1124.0, 800.0))
        .build(&event_loop)?;
    // Nothing is left on disk: the session's only home is the app's encrypted store.
    #[cfg(target_os = "windows")]
    let (mut temp_web_dir, owns_temp_dir): (Option<std::path::PathBuf>, bool) = {
        if let Some(provided) = std::env::var_os("UPLOOK_SIGNIN_DATA_DIR") {
            (Some(std::path::PathBuf::from(provided)), false)
        } else {
            use std::collections::hash_map::RandomState;
            use std::hash::{BuildHasher, Hasher};
            let base = std::env::temp_dir();
            let mut h = RandomState::new().build_hasher();
            h.write_u32(std::process::id());
            h.write_u128(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0),
            );
            let dir = base.join(format!(
                "uplook-signin-{}-{:016x}",
                std::process::id(),
                h.finish()
            ));
            std::fs::create_dir(&dir)?;
            (Some(dir), true)
        }
    };
    #[cfg(target_os = "windows")]
    let mut web_context = wry::WebContext::new(temp_web_dir.clone());
    #[cfg(target_os = "windows")]
    let builder = WebViewBuilder::new_with_web_context(&mut web_context);
    #[cfg(not(target_os = "windows"))]
    let builder = WebViewBuilder::new();
    let builder = builder
        .with_url(&url)
        .with_incognito(true)
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .with_navigation_handler(move |target| {
            navigation_allowed(&target, &nav_site, allow_local_http)
        });
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let webview = builder.build(&window)?;
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        builder.build_gtk(window.default_vbox().ok_or("window has no container")?)?
    };

    #[cfg(target_os = "windows")]
    let cleanup_dir = temp_web_dir.take();
    #[cfg(target_os = "windows")]
    let mut webview_opt = Some(webview);
    let (mut seen, mut unchanged, mut checks) = (Vec::new(), 0, 0);
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let finish = |code: i32, control_flow: &mut ControlFlow| {
            #[cfg(target_os = "windows")]
            if owns_temp_dir && let Some(dir) = &cleanup_dir {
                let _ = std::fs::remove_dir_all(dir);
            }
            *control_flow = ControlFlow::ExitWithCode(code);
        };
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                #[cfg(target_os = "windows")]
                let _ = webview_opt.take();
                finish(1, control_flow);
                return;
            }
            Event::WindowEvent {
                event: WindowEvent::KeyboardInput { event, .. },
                ..
            } if event.logical_key == Key::Escape && event.state == ElementState::Pressed => {
                #[cfg(target_os = "windows")]
                let _ = webview_opt.take();
                finish(1, control_flow);
                return;
            }
            Event::UserEvent(Tick) => {}
            _ => return,
        }
        #[cfg(target_os = "windows")]
        let Some(webview_ref) = webview_opt.as_ref() else {
            return;
        };
        #[cfg(not(target_os = "windows"))]
        let webview_ref = &webview;
        // Includes HttpOnly cookies, which page script could not read.
        let mut cookies = webview_ref.cookies().unwrap_or_default();
        cookies.retain(|cookie| cookie.domain().is_some_and(|domain| within(domain, &site)));
        if !cookies.iter().any(|cookie| cookie.name() == SESSION_COOKIE) {
            return;
        }
        // Only the login's own cookies: the page's others may never stop changing.
        let mut login: Vec<_> = cookies
            .iter()
            .filter(|cookie| cookie.name().starts_with("Starlink.Com."))
            .map(|cookie| (cookie.name().to_owned(), cookie.value().to_owned()))
            .collect();
        login.sort();
        checks += 1;
        unchanged = if login == seen { unchanged + 1 } else { 0 };
        seen = login;
        if unchanged >= SETTLED || checks >= GIVE_UP_SETTLING {
            let pairs: Vec<_> = cookies.iter().map(|c| [c.name(), c.value()]).collect();
            let mut payload = serde_json::json!(pairs).to_string();
            let sent = writeln!(std::io::stdout(), "{payload}");
            // SAFETY: Writing zero bytes preserves valid UTF-8.
            for b in unsafe { payload.as_bytes_mut() } {
                unsafe { std::ptr::write_volatile(b, 0) };
            }
            std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
            payload.clear();
            #[cfg(target_os = "windows")]
            let _ = webview_opt.take();
            finish(if sent.is_ok() { 0 } else { 2 }, control_flow);
        }
    });
}
