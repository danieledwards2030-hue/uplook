//! The Starlink sign-in window, as its own short-lived process: a web view and the
//! app's window each want to own the event loop, and only this one needs WebKit.
//!
//! The window closes itself once the durable session cookie exists, and the cookies
//! go to the parent as one JSON line on stdout. That line is a live credential: it
//! belongs on a pipe, so a terminal is refused. Exit code 1 means cancelled.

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

/// `https://www.starlink.com/account` → `starlink.com`.
fn site_of(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = host_port.split(':').next().unwrap_or(host_port);
    let lower = host.to_ascii_lowercase();
    lower.strip_prefix("www.").unwrap_or(&lower).to_owned()
}

/// The session spans subdomains, so a cookie counts anywhere under the site.
fn within(domain: &str, site: &str) -> bool {
    let domain = domain.trim_start_matches('.').to_ascii_lowercase();
    let site = site.to_ascii_lowercase();
    domain == site
        || domain
            .strip_suffix(&site)
            .is_some_and(|rest| rest.ends_with('.'))
}

fn navigation_allowed(target: &str, nav_site: &str, allow_local_http: bool) -> bool {
    let lower = target.to_ascii_lowercase();
    if lower == "about:blank" || lower == "about:srcdoc" || lower.starts_with("blob:") {
        return true;
    }
    if lower.starts_with("http://") {
        return allow_local_http && within(&site_of(target), nav_site);
    }
    if lower.starts_with("https://") {
        // WebView2 fires NavigationStarting only for top-level navigations, so restrict
        // HTTPS strictly to the login site. WebKitGTK fires decide-policy for iframes too,
        // so allow HTTPS subframes while still blocking non-HTTPS schemes.
        if cfg!(windows) {
            return within(&site_of(target), nav_site);
        }
        return true;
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
    let url = std::env::var("UPLOOK_SIGNIN_URL").unwrap_or_else(|_| LOGIN_URL.into());
    let site = site_of(&url);
    let allow_local_http = url != LOGIN_URL;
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
    let builder = WebViewBuilder::new()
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

    let (mut seen, mut unchanged, mut checks) = (Vec::new(), 0, 0);
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::ExitWithCode(1);
                return;
            }
            Event::WindowEvent {
                event: WindowEvent::KeyboardInput { event, .. },
                ..
            } if event.logical_key == Key::Escape && event.state == ElementState::Pressed => {
                *control_flow = ControlFlow::ExitWithCode(1);
                return;
            }
            Event::UserEvent(Tick) => {}
            _ => return,
        }
        // Includes HttpOnly cookies, which page script could not read.
        let mut cookies = webview.cookies().unwrap_or_default();
        cookies.retain(|cookie| cookie.domain().is_some_and(|domain| within(domain, &site)));
        if !cookies.iter().any(|cookie| cookie.name() == SESSION_COOKIE) {
            return;
        }
        // Only the login's own cookies: the page's others may never stop changing.
        let login: Vec<_> = cookies
            .iter()
            .filter(|cookie| cookie.name().starts_with("Starlink.Com."))
            .map(|cookie| (cookie.name().to_owned(), cookie.value().to_owned()))
            .collect();
        checks += 1;
        unchanged = if login == seen { unchanged + 1 } else { 0 };
        seen = login;
        if unchanged >= SETTLED || checks >= GIVE_UP_SETTLING {
            let pairs: Vec<_> = cookies.iter().map(|c| [c.name(), c.value()]).collect();
            let sent = writeln!(std::io::stdout(), "{}", serde_json::json!(pairs));
            *control_flow = ControlFlow::ExitWithCode(if sent.is_ok() { 0 } else { 2 });
        }
    });
}
