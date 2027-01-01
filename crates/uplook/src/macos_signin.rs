//! Direct macOS sign-in window using `WKWebView` in a plain `NSWindow` (no `wry`, no `tao`,
//! no private WebKit keys). Uses a non-persistent data store, keeps the 3 settle checks,
//! cancels on close/Escape, and handles Command-V/C/X/A/Z directly in `performKeyEquivalent:`.

#[cfg(target_os = "macos")]
mod imp {
    use block2::{DynBlock, RcBlock};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject, ProtocolObject, Sel};
    use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit::{
        NSApplication, NSBackingStoreType, NSEvent, NSEventModifierFlags, NSView, NSWindow,
        NSWindowDelegate, NSWindowStyleMask,
    };
    use objc2_foundation::{
        MainThreadMarker, NSNotification, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
        NSURL, NSURLRequest,
    };
    use objc2_web_kit::{WKWebView, WKWebViewConfiguration, WKWebsiteDataStore};
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use uplook_cloud::Session;

    const LOGIN_URL: &str = "https://www.starlink.com/account";
    const SESSION_COOKIE: &str = "Starlink.Com.Sso";
    const SETTLED: usize = 3;
    const GIVE_UP_SETTLING: usize = 12;
    const CHECK_EVERY: Duration = Duration::from_millis(700);

    #[link(name = "WebKit", kind = "framework")]
    unsafe extern "C" {}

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
        let lower = host.trim().to_ascii_lowercase();
        let valid = !lower.is_empty()
            && (lower == "::1"
                || lower
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.'));
        if valid { lower } else { String::new() }
    }

    fn normalize_host(host: &str) -> String {
        let lower = host
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        lower.strip_prefix("www.").unwrap_or(&lower).to_owned()
    }

    fn site_of(url: &str) -> String {
        let raw = raw_host_of(url);
        if raw.is_empty() {
            return String::new();
        }
        raw.strip_prefix("www.").unwrap_or(&raw).to_owned()
    }

    fn url_host(url: Option<&NSURL>) -> Option<String> {
        let raw = url?.host()?.to_string();
        let norm = normalize_host(&raw);
        (!norm.is_empty()).then_some(norm)
    }

    fn is_loopback_host(host: &str) -> bool {
        matches!(host, "127.0.0.1" | "localhost" | "::1")
    }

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

    struct CloseDelegateIvars {
        closed: Arc<AtomicBool>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = CloseDelegateIvars]
        struct CloseDelegate;

        unsafe impl NSObjectProtocol for CloseDelegate {}

        unsafe impl NSWindowDelegate for CloseDelegate {
            #[unsafe(method(windowWillClose:))]
            unsafe fn will_close(&self, _notification: &NSNotification) {
                self.ivars().closed.store(true, Ordering::SeqCst);
            }
        }
    );

    impl CloseDelegate {
        fn new(mtm: MainThreadMarker, closed: Arc<AtomicBool>) -> Retained<Self> {
            let this = mtm
                .alloc::<CloseDelegate>()
                .set_ivars(CloseDelegateIvars { closed });
            unsafe { msg_send![super(this), init] }
        }
    }

    struct NavDelegateIvars {
        site: String,
        allow_local_http: bool,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = NavDelegateIvars]
        struct NavDelegate;

        unsafe impl NSObjectProtocol for NavDelegate {}

        impl NavDelegate {
            #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
            unsafe fn decide_policy(
                &self,
                _webview: &AnyObject,
                action: &AnyObject,
                decision_handler: &DynBlock<dyn Fn(isize)>,
            ) {
                const CANCEL: isize = 0;
                const ALLOW: isize = 1;
                let request: *const NSURLRequest = unsafe { msg_send![action, request] };
                let url_opt: Option<Retained<NSURL>> = (!request.is_null())
                    .then(|| unsafe { (*request).URL() })
                    .flatten();
                let url_s = url_opt
                    .as_ref()
                    .and_then(|u| u.absoluteString())
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let lower = url_s.to_ascii_lowercase();
                if lower == "about:blank" {
                    decision_handler.call((ALLOW,));
                    return;
                }
                let open_external_https = |url: Option<&NSURL>| {
                    if let (Some(u), Some(ws_cls)) = (url, AnyClass::get(c"NSWorkspace")) {
                        unsafe {
                            let ws: Retained<AnyObject> = msg_send![ws_cls, sharedWorkspace];
                            let _: Bool = msg_send![&ws, openURL: u];
                        }
                    }
                };
                let target_frame: *const AnyObject = unsafe { msg_send![action, targetFrame] };
                if target_frame.is_null() {
                    let nav_type: isize = unsafe { msg_send![action, navigationType] };
                    if nav_type == 0 && lower.starts_with("https://") {
                        open_external_https(url_opt.as_deref());
                    }
                    decision_handler.call((CANCEL,));
                    return;
                }
                let parsed_host = url_host(url_opt.as_deref());
                let is_local_http = self.ivars().allow_local_http
                    && lower.starts_with("http://")
                    && parsed_host.as_deref().is_some_and(is_loopback_host);
                let is_main_frame: Bool = unsafe { msg_send![target_frame, isMainFrame] };
                if !is_main_frame.as_bool() {
                    let allowed = lower.starts_with("https://")
                        || lower.starts_with("about:")
                        || lower.starts_with("blob:")
                        || is_local_http;
                    decision_handler.call((if allowed { ALLOW } else { CANCEL },));
                    return;
                }
                let allowed_main = (lower.starts_with("https://")
                    && parsed_host
                        .as_deref()
                        .is_some_and(|h| within(h, &self.ivars().site)))
                    || is_local_http;
                if allowed_main {
                    decision_handler.call((ALLOW,));
                } else {
                    let nav_type: isize = unsafe { msg_send![action, navigationType] };
                    if nav_type == 0 && lower.starts_with("https://") {
                        open_external_https(url_opt.as_deref());
                    }
                    decision_handler.call((CANCEL,));
                }
            }
        }
    );

    impl NavDelegate {
        fn new(mtm: MainThreadMarker, site: String, allow_local_http: bool) -> Retained<Self> {
            let this = mtm.alloc::<NavDelegate>().set_ivars(NavDelegateIvars {
                site,
                allow_local_http,
            });
            unsafe { msg_send![super(this), init] }
        }
    }

    struct WebViewIvars {
        closed: Arc<AtomicBool>,
    }

    define_class!(
        #[unsafe(super(WKWebView))]
        #[thread_kind = MainThreadOnly]
        #[ivars = WebViewIvars]
        struct SignInWebView;

        unsafe impl NSObjectProtocol for SignInWebView {}

        impl SignInWebView {
            // Ensure Command-V/C/X/A/Z work inside winit/eframe even without a full Edit menu,
            // and allow Escape or Command-W to cancel sign-in cleanly.
            #[unsafe(method(performKeyEquivalent:))]
            unsafe fn perform_key_equivalent(&self, event: &NSEvent) -> Bool {
                let flags = event.modifierFlags();
                let cmd = flags.contains(NSEventModifierFlags::Command);
                let shift = flags.contains(NSEventModifierFlags::Shift);
                let key_code = event.keyCode();
                if !cmd && key_code == 53 {
                    // Escape cancels sign-in.
                    self.ivars().closed.store(true, Ordering::SeqCst);
                    return Bool::YES;
                }
                if cmd && let Some(chars) = event.charactersIgnoringModifiers() {
                    let key = chars.to_string().to_lowercase();
                    let action: Option<Sel> = match key.as_str() {
                        "v" => Some(sel!(paste:)),
                        "c" => Some(sel!(copy:)),
                        "x" => Some(sel!(cut:)),
                        "a" => Some(sel!(selectAll:)),
                        "z" if shift => Some(sel!(redo:)),
                        "z" => Some(sel!(undo:)),
                        "w" => {
                            self.ivars().closed.store(true, Ordering::SeqCst);
                            return Bool::YES;
                        }
                        _ => None,
                    };
                    if let Some(sel) = action {
                        let mtm = MainThreadMarker::new();
                        if let Some(mtm) = mtm {
                            let app = NSApplication::sharedApplication(mtm);
                            let nil_target: *const AnyObject = std::ptr::null();
                            let sent: bool = unsafe {
                                msg_send![&app, sendAction: sel, to: nil_target, from: self]
                            };
                            if sent {
                                return Bool::YES;
                            }
                        }
                    }
                }
                unsafe { msg_send![super(self), performKeyEquivalent: event] }
            }
        }
    );

    type PendingCookies = Arc<Mutex<Option<Vec<(String, String)>>>>;

    pub struct SignInWindow {
        window: Retained<NSWindow>,
        _delegate: Retained<CloseDelegate>,
        webview: Retained<SignInWebView>,
        _nav_delegate: Retained<NavDelegate>,
        closed: Arc<AtomicBool>,
        site: String,
        last_check: Instant,
        in_flight: bool,
        pending_cookies: PendingCookies,
        seen: Vec<(String, String)>,
        unchanged: usize,
        checks: usize,
    }

    pub enum PollState {
        Pending,
        Cancelled,
        Completed(Session),
    }

    impl SignInWindow {
        pub fn open() -> Result<Self, String> {
            let mtm = MainThreadMarker::new()
                .ok_or("Sign-in window must be opened on the main thread.")?;
            #[cfg(not(feature = "app-store"))]
            let url_str = match std::env::var("UPLOOK_SIGNIN_URL") {
                Ok(override_url) => {
                    let lower = override_url.to_ascii_lowercase();
                    let valid_scheme =
                        lower.starts_with("http://") || lower.starts_with("https://");
                    let raw_host = raw_host_of(&override_url);
                    if cfg!(not(debug_assertions)) && !(valid_scheme && is_loopback_host(&raw_host))
                    {
                        return Err(
                            "UPLOOK_SIGNIN_URL must be a loopback address in release builds."
                                .into(),
                        );
                    }
                    override_url
                }
                Err(_) => LOGIN_URL.into(),
            };
            #[cfg(feature = "app-store")]
            let url_str = LOGIN_URL.to_owned();
            let site = site_of(&url_str);
            #[cfg(not(feature = "app-store"))]
            let allow_local_http = url_str != LOGIN_URL && is_loopback_host(&raw_host_of(&url_str));
            #[cfg(feature = "app-store")]
            let allow_local_http = false;

            let rect = NSRect::new(NSPoint::new(100.0, 100.0), NSSize::new(1124.0, 800.0));
            let style = NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Miniaturizable
                | NSWindowStyleMask::Resizable;
            let window = unsafe {
                NSWindow::initWithContentRect_styleMask_backing_defer(
                    mtm.alloc::<NSWindow>(),
                    rect,
                    style,
                    NSBackingStoreType::Buffered,
                    false,
                )
            };
            unsafe { window.setReleasedWhenClosed(false) };
            let title = NSString::from_str("Sign in to Starlink");
            window.setTitle(&title);

            let closed = Arc::new(AtomicBool::new(false));
            let delegate = CloseDelegate::new(mtm, Arc::clone(&closed));
            let delegate_proto = ProtocolObject::from_ref(&*delegate);
            window.setDelegate(Some(delegate_proto));

            let config = unsafe { WKWebViewConfiguration::new(mtm) };
            let store = unsafe { WKWebsiteDataStore::nonPersistentDataStore(mtm) };
            unsafe { config.setWebsiteDataStore(&store) };

            let webview: Retained<SignInWebView> = unsafe {
                let this = mtm.alloc::<SignInWebView>().set_ivars(WebViewIvars {
                    closed: Arc::clone(&closed),
                });
                msg_send![super(this), initWithFrame: rect, configuration: &*config]
            };

            let nav_delegate = NavDelegate::new(mtm, site.clone(), allow_local_http);
            unsafe {
                let (): () = msg_send![&webview, setNavigationDelegate: Some(&*nav_delegate)];
            }

            let view_ref: &NSView = unsafe { &*(Retained::as_ptr(&webview) as *const NSView) };
            window.setContentView(Some(view_ref));
            let _ = window.makeFirstResponder(Some(view_ref));

            let ns_url_str = NSString::from_str(&url_str);
            let ns_url =
                NSURL::URLWithString(&ns_url_str).ok_or("Could not parse Starlink sign-in URL.")?;
            let req = NSURLRequest::requestWithURL(&ns_url);
            unsafe {
                let _: Option<Retained<AnyObject>> = msg_send![&webview, loadRequest: &*req];
            }

            window.center();
            window.makeKeyAndOrderFront(None);

            Ok(Self {
                window,
                _delegate: delegate,
                webview,
                _nav_delegate: nav_delegate,
                closed,
                site,
                last_check: Instant::now(),
                in_flight: false,
                pending_cookies: Arc::new(Mutex::new(None)),
                seen: Vec::new(),
                unchanged: 0,
                checks: 0,
            })
        }

        pub fn poll(&mut self) -> PollState {
            if self.closed.load(Ordering::SeqCst) {
                self.close();
                return PollState::Cancelled;
            }

            if let Ok(mut guard) = self.pending_cookies.lock()
                && let Some(cookies) = guard.take()
            {
                self.in_flight = false;
                if cookies.iter().any(|(name, _)| name == SESSION_COOKIE) {
                    let sso_cookies: Vec<(String, String)> = cookies
                        .iter()
                        .filter(|(name, _)| name.starts_with("Starlink.Com."))
                        .cloned()
                        .collect();
                    if sso_cookies == self.seen {
                        self.unchanged += 1;
                    } else {
                        self.seen = sso_cookies;
                        self.unchanged = 0;
                    }
                    self.checks += 1;
                    if self.unchanged >= SETTLED || self.checks >= GIVE_UP_SETTLING {
                        self.seen.clear();
                        self.close();
                        return PollState::Completed(Session::new(cookies));
                    }
                }
            }

            if !self.in_flight && self.last_check.elapsed() >= CHECK_EVERY {
                self.last_check = Instant::now();
                self.in_flight = true;
                let site = self.site.clone();
                let slot = Arc::clone(&self.pending_cookies);
                let block = RcBlock::new(move |cookies: NonNull<AnyObject>| {
                    let mut pairs = Vec::new();
                    unsafe {
                        let count: usize = msg_send![cookies.as_ref(), count];
                        for i in 0..count {
                            let c: *mut AnyObject = msg_send![cookies.as_ref(), objectAtIndex: i];
                            if c.is_null() {
                                continue;
                            }
                            let domain: *mut NSString = msg_send![c, domain];
                            if domain.is_null() {
                                continue;
                            }
                            let domain_s = (*domain).to_string();
                            if !within(&domain_s, &site) {
                                continue;
                            }
                            let name: *mut NSString = msg_send![c, name];
                            let value: *mut NSString = msg_send![c, value];
                            if !name.is_null() && !value.is_null() {
                                pairs.push(((*name).to_string(), (*value).to_string()));
                            }
                        }
                    }
                    // Ensure stable comparison order across settle checks.
                    pairs.sort();
                    if let Ok(mut g) = slot.lock() {
                        *g = Some(pairs);
                    }
                });
                let _ = AnyClass::get(c"WKHTTPCookieStore");
                unsafe {
                    let cfg: Retained<AnyObject> = msg_send![&self.webview, configuration];
                    let ds: Retained<AnyObject> = msg_send![&cfg, websiteDataStore];
                    let cs: Retained<AnyObject> = msg_send![&ds, httpCookieStore];
                    let (): () = msg_send![&cs, getAllCookies: &*block];
                }
            }

            PollState::Pending
        }

        pub fn close(&self) {
            let nil_delegate: Option<&AnyObject> = None;
            unsafe {
                let (): () = msg_send![&self.webview, setNavigationDelegate: nil_delegate];
            }
            self.window.setDelegate(None);
            self.window.orderOut(None);
        }
    }

    impl Drop for SignInWindow {
        fn drop(&mut self) {
            self.close();
        }
    }
}

#[cfg(target_os = "macos")]
pub use imp::{PollState, SignInWindow};
