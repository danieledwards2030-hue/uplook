//! Trial B (Test 2): separate sign-in helper spawned from the sandboxed main app.
//! Prints ONLY cookie names, domains, HttpOnly flags, and counts — NEVER cookie values.

use serde_json::json;
use std::io::{IsTerminal, Write};
use std::time::Duration;
use tao::event::{ElementState, Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::keyboard::Key;
use tao::window::WindowBuilder;
use wry::WebViewBuilder;

const DEFAULT_URL: &str = "https://www.starlink.com/account";
const SESSION_COOKIE: &str = "Starlink.Com.Sso";
const LOCAL_TEST_COOKIE: &str = "Uplook.Trial.HttpOnly";
const CHECK_EVERY: Duration = Duration::from_millis(600);

fn site_of(url: &str) -> String {
    let host = url.split("://").nth(1).unwrap_or(url);
    let host = host.split(['/', ':']).next().unwrap_or(host);
    host.strip_prefix("www.").unwrap_or(host).to_owned()
}

fn within(domain: &str, site: &str) -> bool {
    let domain = domain.trim_start_matches('.');
    domain == site
        || domain
            .strip_suffix(site)
            .is_some_and(|rest| rest.ends_with('.'))
}

#[derive(Debug)]
struct Tick;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::io::stdout().is_terminal() {
        return Err("uplook-mas-signin writes JSON summary to a pipe".into());
    }
    let url = std::env::args()
        .nth(1)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_URL.to_owned());
    let site = site_of(&url);
    let target_cookie = if site == "127.0.0.1" || site == "localhost" {
        LOCAL_TEST_COOKIE
    } else {
        SESSION_COOKIE
    };

    let event_loop = EventLoopBuilder::<Tick>::with_user_event().build();
    let ticker = event_loop.create_proxy();
    std::thread::spawn(move || {
        while ticker.send_event(Tick).is_ok() {
            std::thread::sleep(CHECK_EVERY);
        }
    });

    let window = WindowBuilder::new()
        .with_title("Trial B (Separate Helper) — Sign in")
        .with_inner_size(tao::dpi::LogicalSize::new(1024.0, 740.0))
        .build(&event_loop)?;

    let builder = WebViewBuilder::new().with_url(&url).with_incognito(true);
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let webview = builder.build(&window)?;
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let webview = {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        builder.build_gtk(window.default_vbox().ok_or("window has no container")?)?
    };

    let mut settled = 0usize;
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

        let mut cookies = webview.cookies().unwrap_or_default();
        cookies.retain(|c| c.domain().is_some_and(|d| within(d, &site)));
        let has_target = cookies.iter().any(|c| c.name() == target_cookie);
        if has_target {
            settled += 1;
            if settled >= 2 {
                // Report ONLY metadata — NEVER cookie values.
                let summary: Vec<_> = cookies
                    .iter()
                    .map(|c| {
                        json!({
                            "name": c.name(),
                            "domain": c.domain().unwrap_or(""),
                            "httpOnly": c.http_only().unwrap_or(false),
                        })
                    })
                    .collect();
                let target_http_only = cookies
                    .iter()
                    .find(|c| c.name() == target_cookie)
                    .and_then(|c| c.http_only())
                    .unwrap_or(false);
                let out = json!({
                    "targetCookie": target_cookie,
                    "targetPresent": true,
                    "targetHttpOnly": target_http_only,
                    "count": summary.len(),
                    "cookies": summary,
                });
                let _ = writeln!(std::io::stdout(), "{out}");
                let _ = std::io::stdout().flush();
                *control_flow = ControlFlow::ExitWithCode(0);
            }
        }
    });
}
