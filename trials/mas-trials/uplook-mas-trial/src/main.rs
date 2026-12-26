//! Uplook Mac App Store Trials A & B.
//! - Contacts NO dish, NO router, and reads NO real Uplook data, login, or LaunchAgent.
//! - Keeps ALL files inside `<App Group>/trial/` with a button to delete them.
//! - Only contacts Starlink when the user clicks a Starlink sign-in button in Trial B.
//! - Prints ONLY cookie names, domains, HttpOnly flags, and counts — NEVER cookie values.

#[path = "../../shared.rs"]
mod shared;

use eframe::egui::{self, Color32, RichText};
use shared::{
    APP_GROUP, Heartbeat, HostAddrSummary, NotifyResult, OffCheck, TrialEvents, boot_id,
    current_bundle_id, keychain_delete, keychain_set, now_ms, probe_host_addresses, read_json,
    request_and_post_notification, trial_dir, write_json,
};
use std::fs::{self, File};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

#[cfg(target_os = "macos")]
const AGENT_PLIST: &str = "net.etherealpulse.uplook.recorder.plist";
const STARLINK_URL: &str = "https://www.starlink.com/account";
const STARLINK_COOKIE: &str = "Starlink.Com.Sso";

const GREEN: Color32 = Color32::from_rgb(76, 195, 138);
const RED: Color32 = Color32::from_rgb(235, 95, 95);
const AMBER: Color32 = Color32::from_rgb(235, 185, 76);
const MUTED: Color32 = Color32::from_rgb(160, 168, 180);

// Explicitly link ServiceManagement and AppKit so class lookups never fail due to lazy loading.
#[cfg(target_os = "macos")]
#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

#[cfg(target_os = "macos")]
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

#[derive(Debug, Clone, Default)]
struct SignInResult {
    label: String,
    ok: bool,
    cancelled: bool,
    message: String,
    target_cookie: String,
    target_present: bool,
    target_http_only: bool,
    count: usize,
    cookies: Vec<(String, String, bool)>,
}

#[cfg(target_os = "macos")]
fn sm_agent_status() -> (isize, &'static str) {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSString;

    let Some(cls) = AnyClass::get(c"SMAppService") else {
        return (-2, "ServiceManagement unavailable");
    };
    unsafe {
        let name = NSString::from_str(AGENT_PLIST);
        let svc: *mut AnyObject = msg_send![cls, agentServiceWithPlistName: &*name];
        if svc.is_null() {
            return (-1, "Unavailable");
        }
        let status: isize = msg_send![svc, status];
        let label = match status {
            0 => "Not registered (Off)",
            1 => "Enabled (On)",
            2 => "Requires approval (Off in System Settings)",
            3 => "Not found",
            _ => "Unknown",
        };
        (status, label)
    }
}

#[cfg(not(target_os = "macos"))]
fn sm_agent_status() -> (isize, &'static str) {
    (-1, "macOS only")
}

#[cfg(target_os = "macos")]
fn sm_agent_register() -> Result<(), String> {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSError, NSString};

    let cls = AnyClass::get(c"SMAppService").ok_or("SMAppService class not loaded")?;
    unsafe {
        let name = NSString::from_str(AGENT_PLIST);
        let svc: *mut AnyObject = msg_send![cls, agentServiceWithPlistName: &*name];
        if svc.is_null() {
            return Err("SMAppService returned nil".into());
        }
        let mut err: *mut NSError = std::ptr::null_mut();
        let ok: bool = msg_send![svc, registerAndReturnError: &mut err];
        if ok {
            Ok(())
        } else if !err.is_null() {
            Err((*err).localizedDescription().to_string())
        } else {
            Err("registerAndReturnError returned false".into())
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn sm_agent_register() -> Result<(), String> {
    Err("macOS only".into())
}

#[cfg(target_os = "macos")]
fn sm_agent_unregister() -> Result<(), String> {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSError, NSString};

    let cls = AnyClass::get(c"SMAppService").ok_or("SMAppService class not loaded")?;
    unsafe {
        let name = NSString::from_str(AGENT_PLIST);
        let svc: *mut AnyObject = msg_send![cls, agentServiceWithPlistName: &*name];
        if svc.is_null() {
            return Err("SMAppService returned nil".into());
        }
        let mut err: *mut NSError = std::ptr::null_mut();
        let ok: bool = msg_send![svc, unregisterAndReturnError: &mut err];
        if ok {
            Ok(())
        } else if !err.is_null() {
            Err((*err).localizedDescription().to_string())
        } else {
            Err("unregisterAndReturnError returned false".into())
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn sm_agent_unregister() -> Result<(), String> {
    Err("macOS only".into())
}

/// Launch a second instance of `UplookRecorder.app` through `NSWorkspace`
/// (with `createsNewApplicationInstance = true`), avoiding bare subprocess spawn.
#[cfg(target_os = "macos")]
fn launch_second_recorder_instance(on_done: impl Fn(Result<String, String>) + Send + 'static) {
    use block2::RcBlock;
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSBundle, NSError, NSURL};
    use std::sync::{Arc, Mutex};

    let recorder_url = NSBundle::mainBundle()
        .bundleURL()
        .URLByAppendingPathComponent(&objc2_foundation::NSString::from_str(
            "Contents/Library/LoginItems/UplookRecorder.app",
        ));
    let Some(url): Option<Retained<NSURL>> = recorder_url else {
        on_done(Err("Could not build URL for UplookRecorder.app".into()));
        return;
    };
    let (Some(ws_cls), Some(cfg_cls)) = (
        AnyClass::get(c"NSWorkspace"),
        AnyClass::get(c"NSWorkspaceOpenConfiguration"),
    ) else {
        on_done(Err("NSWorkspace classes unavailable".into()));
        return;
    };
    let cb = Arc::new(Mutex::new(Some(
        Box::new(on_done) as Box<dyn Fn(Result<String, String>) + Send>
    )));
    unsafe {
        let ws: Retained<AnyObject> = msg_send![ws_cls, sharedWorkspace];
        let cfg: Retained<AnyObject> = msg_send![cfg_cls, configuration];
        let (): () = msg_send![&cfg, setCreatesNewApplicationInstance: true];
        let (): () = msg_send![&cfg, setActivates: false];
        let cb2 = Arc::clone(&cb);
        let block = RcBlock::new(move |_app: *mut AnyObject, err: *mut NSError| {
            let res = if err.is_null() {
                Ok("Launched second UplookRecorder.app instance via NSWorkspace".into())
            } else {
                Err((*err).localizedDescription().to_string())
            };
            if let Some(done) = cb2.lock().ok().and_then(|mut g| g.take()) {
                done(res);
            }
        });
        let (): () = msg_send![
            &ws,
            openApplicationAtURL: &*url,
            configuration: &*cfg,
            completionHandler: &*block
        ];
    }
}

#[cfg(not(target_os = "macos"))]
fn launch_second_recorder_instance(on_done: impl Fn(Result<String, String>) + Send + 'static) {
    on_done(Err("macOS only".into()));
}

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

fn parse_signin_json(label: String, text: &str) -> SignInResult {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text.trim()) else {
        return SignInResult {
            label,
            message: "Helper exited cleanly but sent unreadable metadata.".into(),
            ..Default::default()
        };
    };
    let mut cookies = Vec::new();
    if let Some(arr) = v["cookies"].as_array() {
        for item in arr {
            cookies.push((
                item["name"].as_str().unwrap_or("").to_owned(),
                item["domain"].as_str().unwrap_or("").to_owned(),
                item["httpOnly"].as_bool().unwrap_or(false),
            ));
        }
    }
    let target_present = v["targetPresent"].as_bool().unwrap_or(false);
    let target_http_only = v["targetHttpOnly"].as_bool().unwrap_or(false);
    SignInResult {
        label,
        ok: target_present,
        cancelled: false,
        message: if target_present {
            "Cookie metadata received (values omitted).".into()
        } else {
            "Target cookie was not found.".into()
        },
        target_cookie: v["targetCookie"].as_str().unwrap_or("").to_owned(),
        target_present,
        target_http_only,
        count: v["count"].as_u64().unwrap_or(cookies.len() as u64) as usize,
        cookies,
    }
}

fn run_helper_signin(label: String, url: String) -> SignInResult {
    let Ok(exe) = std::env::current_exe() else {
        return SignInResult {
            label,
            message: "Could not find current executable path.".into(),
            ..Default::default()
        };
    };
    let helper = exe.with_file_name("uplook-mas-signin");
    let mut child = match Command::new(&helper)
        .arg(&url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return SignInResult {
                label,
                message: format!("Could not launch helper: {e}"),
                ..Default::default()
            };
        }
    };
    let mut out = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        let _ = pipe.read_to_string(&mut out);
    }
    match child.wait().ok().and_then(|s| s.code()) {
        Some(0) => parse_signin_json(label, &out),
        Some(1) => SignInResult {
            label,
            cancelled: true,
            message: "Cancelled (window closed).".into(),
            ..Default::default()
        },
        code => SignInResult {
            label,
            message: format!("Helper exited unexpectedly (code {code:?})."),
            ..Default::default()
        },
    }
}

// --- Trial B Test 1: Plain NSWindow + NSWindowDelegate (NO tao!) ---

#[cfg(target_os = "macos")]
mod in_process {
    use objc2::rc::Retained;
    use objc2::runtime::NSObject;
    use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
    use objc2_app_kit::{
        NSBackingStoreType, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
    };
    use objc2_foundation::{
        MainThreadMarker, NSNotification, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
    };
    use raw_window_handle::{
        AppKitWindowHandle, HandleError, HasWindowHandle, RawWindowHandle, WindowHandle,
    };
    use std::ffi::c_void;
    use std::ptr::NonNull;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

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

    struct RawNsViewHandle(NonNull<c_void>);
    impl HasWindowHandle for RawNsViewHandle {
        fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
            let h = AppKitWindowHandle::new(self.0);
            unsafe { Ok(WindowHandle::borrow_raw(RawWindowHandle::AppKit(h))) }
        }
    }

    pub struct SignInWindow {
        window: Retained<NSWindow>,
        _delegate: Retained<CloseDelegate>,
        pub webview: wry::WebView,
        pub closed: Arc<AtomicBool>,
        pub url_site: String,
        pub target_cookie: String,
        pub label: String,
        pub settled: usize,
        pub last_check_ms: u64,
    }

    impl SignInWindow {
        pub fn open(
            label: String,
            url: String,
            url_site: String,
            target_cookie: String,
            now_ms: u64,
        ) -> Result<Self, String> {
            let mtm = MainThreadMarker::new().ok_or("Not on main thread")?;
            let rect = NSRect::new(NSPoint::new(140.0, 140.0), NSSize::new(980.0, 720.0));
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
            // Keep Rust's Retained<NSWindow> as the owner so closing won't double-free.
            unsafe { window.setReleasedWhenClosed(false) };
            let title = NSString::from_str(&format!("Trial B (In-Process NSWindow) — {label}"));
            window.setTitle(&title);

            let closed = Arc::new(AtomicBool::new(false));
            let delegate = CloseDelegate::new(mtm, Arc::clone(&closed));
            let delegate_proto = objc2::runtime::ProtocolObject::from_ref(&*delegate);
            window.setDelegate(Some(delegate_proto));

            let content_view: Retained<NSView> =
                window.contentView().ok_or("NSWindow has no contentView")?;
            let view_ptr = NonNull::new(Retained::as_ptr(&content_view) as *mut c_void)
                .ok_or("contentView pointer was null")?;
            let handle = RawNsViewHandle(view_ptr);

            let webview = wry::WebViewBuilder::new()
                .with_url(&url)
                .with_incognito(true)
                .build(&handle)
                .map_err(|e| e.to_string())?;

            window.center();
            window.makeKeyAndOrderFront(None);

            Ok(Self {
                window,
                _delegate: delegate,
                webview,
                closed,
                url_site,
                target_cookie,
                label,
                settled: 0,
                last_check_ms: now_ms,
            })
        }

        pub fn close(&self) {
            self.window.orderOut(None);
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod in_process {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    pub struct SignInWindow {
        pub closed: Arc<AtomicBool>,
        pub url_site: String,
        pub target_cookie: String,
        pub label: String,
        pub settled: usize,
        pub last_check_ms: u64,
    }
    impl SignInWindow {
        pub fn open(
            _label: String,
            _url: String,
            _site: String,
            _cookie: String,
            _now_ms: u64,
        ) -> Result<Self, String> {
            Err("In-process NSWindow test runs on macOS only".into())
        }
        pub fn close(&self) {}
    }
}

fn format_addrs(label: &str, a: &HostAddrSummary) -> (Option<bool>, String) {
    if let Some(err) = &a.error {
        return (Some(false), format!("{label}: {err}"));
    }
    let ok = a.ip_found && a.mac_found;
    let ip = if a.ip_found {
        format!("IP {} ({})", a.ip_count, a.ip_sample)
    } else {
        "IP missing".into()
    };
    let mac = if a.mac_found {
        format!("MAC {} ({})", a.mac_count, a.mac_sample)
    } else {
        "MAC missing".into()
    };
    (Some(ok), format!("{label}: {ip} | {mac}"))
}

fn format_notify(r: &NotifyResult) -> (Option<bool>, String) {
    let ok = r.auth_granted == Some(true) && r.delivery_ok == Some(true);
    let mut parts = vec![
        format!("bundle={}", r.bundle_id),
        format!("status={}", r.auth_status),
    ];
    if let Some(e) = &r.auth_error {
        parts.push(format!("authErr={e}"));
    }
    if let Some(e) = &r.delivery_error {
        parts.push(format!("deliverErr={e}"));
    }
    (Some(ok), parts.join(" | "))
}

fn format_duration(s: u64) -> String {
    if s >= 3600 {
        format!("{}h {}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m {}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

struct TrialApp {
    trial_dir: Option<PathBuf>,
    app_addrs: HostAddrSummary,
    last_hb: Option<Heartbeat>,
    events: TrialEvents,
    off_check: Option<OffCheck>,
    sm_code: isize,
    sm_label: &'static str,
    last_poll_ms: u64,
    last_app_beat_ms: u64,
    prev_pid_before_crash: Option<u32>,
    crashed_and_restarted: Option<bool>,
    expected_keychain: Option<String>,
    lock_hold_file: Option<File>,
    lock_hold_until_ms: u64,
    single_instance_rx: Option<Receiver<Result<String, String>>>,
    single_instance_msg: Option<String>,
    single_instance_baseline_dups: usize,
    single_instance_baseline_pid: Option<u32>,
    app_notify_rx: Option<Receiver<NotifyResult>>,
    app_notify_result: Option<NotifyResult>,
    last_message: String,
    signin_rx: Option<Receiver<SignInResult>>,
    signin_results: Vec<SignInResult>,
    in_process: Option<in_process::SignInWindow>,
}

impl TrialApp {
    fn new() -> Self {
        let dir = trial_dir();
        let (events, off_check) = if let Some(d) = &dir {
            let _ = fs::create_dir_all(d);
            let ev: TrialEvents = read_json(&d.join("events.json")).unwrap_or_default();
            let off: Option<OffCheck> = read_json(&d.join("off-check.json"));
            (ev, off)
        } else {
            (TrialEvents::default(), None)
        };
        let (sm_code, sm_label) = sm_agent_status();
        Self {
            trial_dir: dir,
            app_addrs: probe_host_addresses(),
            last_hb: None,
            events,
            off_check,
            sm_code,
            sm_label,
            last_poll_ms: 0,
            last_app_beat_ms: 0,
            prev_pid_before_crash: None,
            crashed_and_restarted: None,
            expected_keychain: None,
            lock_hold_file: None,
            lock_hold_until_ms: 0,
            single_instance_rx: None,
            single_instance_msg: None,
            single_instance_baseline_dups: 0,
            single_instance_baseline_pid: None,
            app_notify_rx: None,
            app_notify_result: None,
            last_message: String::new(),
            signin_rx: None,
            signin_results: Vec::new(),
            in_process: None,
        }
    }

    fn poll_files(&mut self, now: u64) {
        if now.saturating_sub(self.last_poll_ms) < 1000 {
            return;
        }
        self.last_poll_ms = now;
        let (code, label) = sm_agent_status();
        self.sm_code = code;
        self.sm_label = label;

        if let Some(dir) = &self.trial_dir {
            self.last_hb = read_json(&dir.join("heartbeat.json"));
            self.events = read_json(&dir.join("events.json")).unwrap_or_default();
            self.off_check = read_json(&dir.join("off-check.json"));
            if now.saturating_sub(self.last_app_beat_ms) >= 3000 {
                self.last_app_beat_ms = now;
                self.events.last_app_open_ms = now;
                write_json(&dir.join("events.json"), &self.events);
            }
        }
    }

    fn open_in_process_starlink(&mut self) {
        if let Some(prev) = self.in_process.take() {
            prev.close();
        }
        let site = site_of(STARLINK_URL);
        match in_process::SignInWindow::open(
            "Test 1: Starlink (in-process NSWindow)".into(),
            STARLINK_URL.into(),
            site,
            STARLINK_COOKIE.into(),
            now_ms(),
        ) {
            Ok(win) => {
                self.in_process = Some(win);
            }
            Err(e) => {
                self.signin_results.push(SignInResult {
                    label: "Test 1: Starlink (in-process NSWindow)".into(),
                    message: format!("Could not open in-process web view: {e}"),
                    ..Default::default()
                });
            }
        }
    }

    fn poll_in_process(&mut self) {
        let now = now_ms();
        let mut done: Option<SignInResult> = None;
        if let Some(ip) = &mut self.in_process {
            if ip.closed.load(std::sync::atomic::Ordering::SeqCst) {
                done = Some(SignInResult {
                    label: ip.label.clone(),
                    cancelled: true,
                    message: "Cancelled (window closed).".into(),
                    ..Default::default()
                });
            } else {
                #[cfg(target_os = "macos")]
                if now.saturating_sub(ip.last_check_ms) >= 600 {
                    ip.last_check_ms = now;
                    if let Ok(mut cookies) = ip.webview.cookies() {
                        cookies.retain(|c| c.domain().is_some_and(|d| within(d, &ip.url_site)));
                        if cookies.iter().any(|c| c.name() == ip.target_cookie) {
                            ip.settled += 1;
                            if ip.settled >= 2 {
                                let summary: Vec<_> = cookies
                                    .iter()
                                    .map(|c| {
                                        (
                                            c.name().to_owned(),
                                            c.domain().unwrap_or("").to_owned(),
                                            c.http_only().unwrap_or(false),
                                        )
                                    })
                                    .collect();
                                let target_http_only = cookies
                                    .iter()
                                    .find(|c| c.name() == ip.target_cookie)
                                    .and_then(|c| c.http_only())
                                    .unwrap_or(false);
                                done = Some(SignInResult {
                                    label: ip.label.clone(),
                                    ok: true,
                                    cancelled: false,
                                    message:
                                        "In-process cookie metadata received (values omitted)."
                                            .into(),
                                    target_cookie: ip.target_cookie.clone(),
                                    target_present: true,
                                    target_http_only,
                                    count: summary.len(),
                                    cookies: summary,
                                });
                            }
                        }
                    }
                }
                #[cfg(not(target_os = "macos"))]
                let _ = now;
            }
        }
        if let Some(res) = done {
            if let Some(win) = self.in_process.take() {
                win.close();
            }
            self.signin_results.push(res);
        }
    }
}

fn status_row(ui: &mut egui::Ui, label: &str, state: Option<bool>, detail: &str) {
    ui.horizontal_wrapped(|ui| {
        let (badge, color) = match state {
            Some(true) => ("PASS", GREEN),
            Some(false) => ("FAIL", RED),
            None => ("PENDING", AMBER),
        };
        ui.label(RichText::new(badge).strong().color(color));
        ui.label(RichText::new(label).strong());
        if !detail.is_empty() {
            ui.label(RichText::new(format!("— {detail}")).color(MUTED));
        }
    });
}

impl eframe::App for TrialApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        ctx.request_repaint_after(Duration::from_millis(500));

        let now = now_ms();
        self.poll_files(now);

        if self.lock_hold_file.is_some() && now >= self.lock_hold_until_ms {
            self.lock_hold_file = None;
        }
        if let Some(prev) = self.prev_pid_before_crash
            && let Some(hb) = &self.last_hb
            && hb.pid != prev
            && !hb.exited_cleanly
        {
            self.crashed_and_restarted = Some(true);
        }
        if let Some(rx) = &self.single_instance_rx
            && let Ok(res) = rx.try_recv()
        {
            self.single_instance_rx = None;
            self.single_instance_msg = Some(match res {
                Ok(m) => m,
                Err(e) => format!("NSWorkspace launch failed: {e}"),
            });
        }
        if let Some(rx) = &self.app_notify_rx
            && let Ok(res) = rx.try_recv()
        {
            self.app_notify_rx = None;
            self.app_notify_result = Some(res);
        }
        if let Some(rx) = &self.signin_rx
            && let Ok(res) = rx.try_recv()
        {
            self.signin_rx = None;
            self.signin_results.push(res);
        }
        self.poll_in_process();

        let hb_age_s = self
            .last_hb
            .as_ref()
            .map(|h| now.saturating_sub(h.last_ms) / 1000);
        let hb_fresh = hb_age_s.is_some_and(|s| s <= 6)
            && self.last_hb.as_ref().is_some_and(|h| !h.exited_cleanly);

        let cur_boot = boot_id();

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.heading("Uplook Mac App Store Trials (Internal Only)");
                ui.label(
                    RichText::new(
                        "Contacts NO dish, NO router, and reads NO real Uplook data, login, or LaunchAgent. All files stay in <App Group>/trial/.",
                    )
                    .color(MUTED),
                );
                if let Some(dir) = &self.trial_dir {
                    ui.label(
                        RichText::new(format!(
                            "App bundle: {} | Trial folder: {}",
                            current_bundle_id(),
                            dir.display()
                        ))
                        .color(MUTED)
                        .size(11.5),
                    );
                } else {
                    ui.label(
                        RichText::new("FAIL: Could not resolve App Group container.").color(RED),
                    );
                }
                if !self.last_message.is_empty() {
                    ui.add_space(4.0);
                    ui.label(RichText::new(&self.last_message).color(AMBER));
                }

                ui.separator();
                ui.heading("Trial A — Background Recorder (UplookRecorder.app via SMAppService.agent)");
                ui.label(format!("System status: {} (code {})", self.sm_label, self.sm_code));
                if let Some(hb) = &self.last_hb {
                    ui.label(format!(
                        "Recorder PID: {} | Beats: {} | Last beat: {}s ago | Exited cleanly: {} | Starts: {} | Max gap: {}",
                        hb.pid,
                        hb.count,
                        hb_age_s.unwrap_or(0),
                        hb.exited_cleanly,
                        self.events.starts.len(),
                        format_duration(self.events.max_gap_s),
                    ));
                } else {
                    ui.label("Recorder heartbeat: none yet");
                }

                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Turn on").clicked() {
                        if let Some(dir) = &self.trial_dir {
                            let _ = fs::remove_file(dir.join("stop-flag"));
                            let _ = fs::remove_file(dir.join("off-check.json"));
                        }
                        self.off_check = None;
                        self.last_message = match sm_agent_register() {
                            Ok(()) => "Registered SMAppService.agent.".into(),
                            Err(e) => format!("Turn on failed: {e}"),
                        };
                    }
                    if ui.button("Turn off").clicked() {
                        if let Some(dir) = &self.trial_dir {
                            let check = OffCheck {
                                turned_off_at_ms: now_ms(),
                                recorder_pid_at_off: self.last_hb.as_ref().map(|h| h.pid),
                            };
                            write_json(&dir.join("off-check.json"), &check);
                            self.off_check = Some(check);
                            let _ = fs::write(dir.join("stop-flag"), "1");
                        }
                        self.last_message = match sm_agent_unregister() {
                            Ok(()) => "Stopped and unregistered SMAppService.agent.".into(),
                            Err(e) => format!("Turn off error: {e}"),
                        };
                    }
                    if ui.button("Force-quit recorder (self-abort)").clicked() {
                        if let (Some(dir), Some(hb)) = (&self.trial_dir, &self.last_hb) {
                            self.prev_pid_before_crash = Some(hb.pid);
                            self.crashed_and_restarted = None;
                            let _ = fs::write(dir.join("crash-request"), "1");
                            self.last_message = format!(
                                "Asked PID {} to abort itself; waiting for launchd to restart it…",
                                hb.pid
                            );
                        } else {
                            self.last_message = "No running recorder PID yet.".into();
                        }
                    }
                    if ui.button("Test single instance (NSWorkspace)").clicked() {
                        self.single_instance_baseline_dups = self.events.duplicates.len();
                        self.single_instance_baseline_pid = self.last_hb.as_ref().map(|h| h.pid);
                        let (tx, rx) = channel();
                        self.single_instance_rx = Some(rx);
                        launch_second_recorder_instance(move |res| {
                            let _ = tx.send(res);
                        });
                    }
                    if ui.button("Test shared Data Protection Keychain").clicked() {
                        let secret = format!("trial-dp-{}", now_ms());
                        match keychain_set(&secret) {
                            Ok(()) => {
                                self.expected_keychain = Some(secret);
                                if let Some(dir) = &self.trial_dir {
                                    let _ = fs::write(dir.join("keychain-request"), "1");
                                }
                                self.last_message =
                                    "Saved shared Data Protection Keychain item; waiting for recorder…"
                                        .into();
                            }
                            Err(e) => {
                                self.last_message = format!("Keychain write failed: {e}");
                            }
                        }
                    }
                    if ui.button("Test shared file lock (hold 5s)").clicked() {
                        if let Some(dir) = &self.trial_dir
                            && let Ok(f) = File::options()
                                .read(true)
                                .write(true)
                                .create(true)
                                .truncate(false)
                                .open(dir.join("trial-router-write.lock"))
                            && f.try_lock().is_ok()
                        {
                            self.lock_hold_file = Some(f);
                            self.lock_hold_until_ms = now_ms() + 5000;
                            self.last_message =
                                "Holding shared lock for 5s; recorder should observe it busy…"
                                    .into();
                        }
                    }
                    if ui.button("Test notification (app)").clicked() {
                        let (tx, rx) = channel();
                        self.app_notify_rx = Some(rx);
                        request_and_post_notification(
                            "Uplook Trial (Main App)",
                            "Notification permission check for the main app bundle.",
                            move |res| {
                                let _ = tx.send(res);
                            },
                        );
                    }
                    if ui.button("Test notification (recorder)").clicked() {
                        if let Some(dir) = &self.trial_dir {
                            let _ = fs::write(dir.join("notify-request"), "1");
                            self.last_message =
                                "Asked UplookRecorder.app to request permission and send a notification…"
                                    .into();
                        }
                    }
                    if ui.button("Refresh host addresses").clicked() {
                        self.app_addrs = probe_host_addresses();
                    }
                });

                ui.add_space(6.0);
                status_row(
                    ui,
                    "App Group container",
                    Some(self.trial_dir.is_some()),
                    APP_GROUP,
                );
                status_row(
                    ui,
                    "Recorder running & heartbeating",
                    if self.last_hb.is_none() {
                        None
                    } else {
                        Some(hb_fresh)
                    },
                    if hb_fresh {
                        "Fresh heartbeat"
                    } else {
                        "Not currently ticking"
                    },
                );
                status_row(
                    ui,
                    "Restarts after forced abort",
                    self.crashed_and_restarted,
                    "Click Force-quit recorder (self-abort) while On",
                );
                let dup_ok = if self.events.duplicates.len() > self.single_instance_baseline_dups
                    && self
                        .single_instance_baseline_pid
                        .zip(self.last_hb.as_ref().map(|h| h.pid))
                        .is_some_and(|(a, b)| a == b)
                {
                    Some(true)
                } else {
                    self.single_instance_msg
                        .as_deref()
                        .filter(|m| m.contains("failed"))
                        .map(|_| false)
                };
                status_row(
                    ui,
                    "Single instance (NSWorkspace)",
                    dup_ok,
                    self.single_instance_msg
                        .as_deref()
                        .unwrap_or("Click Test single instance (NSWorkspace)"),
                );
                let kc_state = self.expected_keychain.as_ref().and_then(|exp| {
                    self.last_hb.as_ref().and_then(|hb| {
                        if let Some(val) = &hb.keychain_value {
                            Some(val == exp)
                        } else if hb.keychain_error.is_some() {
                            Some(false)
                        } else {
                            None
                        }
                    })
                });
                status_row(
                    ui,
                    "Shared Data Protection Keychain (read by recorder)",
                    kc_state,
                    self.last_hb
                        .as_ref()
                        .and_then(|h| h.keychain_error.as_deref())
                        .unwrap_or("Click Test shared Data Protection Keychain"),
                );
                status_row(
                    ui,
                    "Shared file lock observed busy",
                    self.last_hb
                        .as_ref()
                        .and_then(|h| h.lock_busy_seen.then_some(true)),
                    "Click Test shared file lock (hold 5s)",
                );
                let (an_ok, an_msg) = self
                    .app_notify_result
                    .as_ref()
                    .map(format_notify)
                    .unwrap_or((None, "Click Test notification (app)".into()));
                status_row(ui, "Apple notification (main app)", an_ok, &an_msg);

                let (rn_ok, rn_msg) = self
                    .last_hb
                    .as_ref()
                    .and_then(|h| h.notify_result.as_ref())
                    .map(format_notify)
                    .unwrap_or((None, "Click Test notification (recorder)".into()));
                status_row(ui, "Apple notification (recorder)", rn_ok, &rn_msg);

                let (aa_ok, aa_msg) = format_addrs("app", &self.app_addrs);
                status_row(ui, "getifaddrs host addresses (main app)", aa_ok, &aa_msg);
                let (ra_ok, ra_msg) = self
                    .last_hb
                    .as_ref()
                    .map(|h| format_addrs("recorder", &h.host_addrs))
                    .unwrap_or((None, "Waiting for recorder heartbeat".into()));
                status_row(ui, "getifaddrs host addresses (recorder)", ra_ok, &ra_msg);

                status_row(
                    ui,
                    "Recorded while main app closed",
                    self.events.recorded_while_app_closed.then_some(true),
                    "Quit the app for 20+ seconds while On, then reopen",
                );
                let sleep_ok = (self.events.max_gap_s >= 540 && hb_fresh).then_some(true);
                let gap_detail = if let Some(g) = self.events.gaps.last() {
                    format!(
                        "Last gap: {} (app_was_closed={}) | max={} | total gaps={}",
                        format_duration(g.gap_s),
                        g.app_was_closed,
                        format_duration(self.events.max_gap_s),
                        self.events.gaps.len()
                    )
                } else {
                    "Sleep 10 min while On, then wake".into()
                };
                status_row(ui, "Resumed after >= 10 min sleep/gap", sleep_ok, &gap_detail);

                let different_boot = self
                    .last_hb
                    .as_ref()
                    .is_some_and(|h| !h.boot_id.is_empty() && h.boot_id != cur_boot);
                let login_detail = format!(
                    "Recorded starts={} (current boot={})",
                    self.events.starts.len(),
                    if different_boot { "new boot seen" } else { "same boot" }
                );
                status_row(
                    ui,
                    "Stayed recording across logout/login (app closed)",
                    (self.events.recorded_while_app_closed && self.events.starts.len() >= 2 && hb_fresh)
                        .then_some(true),
                    &login_detail,
                );

                if let Some(off) = &self.off_check {
                    let restarted_after_off = self.last_hb.as_ref().is_some_and(|h| {
                        h.last_ms > off.turned_off_at_ms + 3_000
                            || h.started_ms > off.turned_off_at_ms + 1_000
                    }) || self.sm_code == 1;
                    status_row(
                        ui,
                        "Did not restart after being turned off",
                        Some(!restarted_after_off),
                        if restarted_after_off {
                            "Recorder ran or stayed enabled after Turn off!"
                        } else {
                            "No heartbeat or start since Turn off (verify again after logout/login)."
                        },
                    );
                } else {
                    status_row(
                        ui,
                        "Did not restart after being turned off",
                        None,
                        "Click Turn off, then log out and back in",
                    );
                }

                if self.sm_code == 2 && hb_fresh {
                    status_row(
                        ui,
                        "Stopped when turned off in System Settings",
                        Some(false),
                        "Still ticking while disabled in System Settings (thread 848726)!",
                    );
                } else if self.sm_code == 2 && !hb_fresh {
                    status_row(
                        ui,
                        "Stopped when turned off in System Settings",
                        Some(true),
                        "Heartbeat stopped after System Settings toggle off.",
                    );
                }

                ui.separator();
                ui.heading("Trial B — Sign-in Inside Sandbox (metadata only, never values)");
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Test 1 (In-process NSWindow) — Starlink").clicked() {
                        self.open_in_process_starlink();
                    }
                    if ui.button("Test 2 (Separate Helper) — Starlink").clicked()
                        && self.signin_rx.is_none()
                    {
                        let (tx, rx) = channel();
                        self.signin_rx = Some(rx);
                        std::thread::spawn(move || {
                            let _ = tx.send(run_helper_signin(
                                "Test 2: Starlink (separate helper)".into(),
                                STARLINK_URL.into(),
                            ));
                        });
                    }
                    if self.in_process.is_some() && ui.button("Close Test 1 window").clicked() {
                        if let Some(win) = self.in_process.take() {
                            win.close();
                        }
                        self.signin_results.push(SignInResult {
                            label: "Test 1: Starlink (in-process NSWindow)".into(),
                            cancelled: true,
                            message: "Cancelled (window closed).".into(),
                            ..Default::default()
                        });
                    }
                });

                for res in &self.signin_results {
                    ui.add_space(4.0);
                    status_row(
                        ui,
                        &res.label,
                        if res.cancelled { None } else { Some(res.ok) },
                        &format!(
                            "{} | target={} present={} httpOnly={} count={}",
                            res.message,
                            res.target_cookie,
                            res.target_present,
                            res.target_http_only,
                            res.count
                        ),
                    );
                    if !res.cookies.is_empty() {
                        let names: Vec<String> = res
                            .cookies
                            .iter()
                            .map(|(n, d, h)| format!("{n} ({d}, httpOnly={h})"))
                            .collect();
                        ui.label(RichText::new(names.join(", ")).color(MUTED).size(11.0));
                    }
                }

                ui.separator();
                if ui.button("Delete all trial files & unregister").clicked() {
                    if let Some(dir) = &self.trial_dir {
                        let _ = fs::write(dir.join("stop-flag"), "1");
                    }
                    let _ = sm_agent_unregister();
                    let _ = keychain_delete();
                    if let Some(dir) = &self.trial_dir {
                        let _ = fs::remove_dir_all(dir);
                        let _ = fs::create_dir_all(dir);
                    }
                    self.last_hb = None;
                    self.events = TrialEvents::default();
                    self.off_check = None;
                    self.prev_pid_before_crash = None;
                    self.crashed_and_restarted = None;
                    self.expected_keychain = None;
                    self.single_instance_msg = None;
                    self.app_notify_result = None;
                    self.signin_results.clear();
                    self.last_message =
                        "Deleted trial files, trial Keychain item, and unregistered agent.".into();
                }
            });
        });
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([920.0, 820.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Uplook Trials",
        options,
        Box::new(|_cc| Ok(Box::new(TrialApp::new()))),
    )
}
