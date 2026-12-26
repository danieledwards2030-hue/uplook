//! Uplook Mac App Store Trials A & B.
//! - Contacts NO dish, NO router, and reads NO real Uplook data, login, or LaunchAgent.
//! - Keeps ALL files inside <App Group>/trial/ with a button to delete them.
//! - Only contacts Starlink when the user clicks a "Real Starlink sign-in" button in Trial B.

use eframe::egui::{self, Color32, RichText};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const APP_GROUP: &str = "group.net.etherealpulse.uplook.shared";
#[cfg(target_os = "macos")]
const AGENT_PLIST: &str = "net.etherealpulse.uplook.recorder.plist";
#[cfg(target_os = "macos")]
const KEYCHAIN_SERVICE: &str = "net.etherealpulse.uplook.trial";
#[cfg(target_os = "macos")]
const KEYCHAIN_ACCOUNT: &str = "trial-secret";
const STARLINK_URL: &str = "https://www.starlink.com/account";
const LOCAL_TEST_COOKIE: &str = "Uplook.Trial.HttpOnly";
const STARLINK_COOKIE: &str = "Starlink.Com.Sso";

const GREEN: Color32 = Color32::from_rgb(76, 195, 138);
const RED: Color32 = Color32::from_rgb(235, 95, 95);
const AMBER: Color32 = Color32::from_rgb(235, 185, 76);
const MUTED: Color32 = Color32::from_rgb(160, 168, 180);

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct Heartbeat {
    pid: u32,
    started_ms: u64,
    last_ms: u64,
    count: u64,
    keychain_value: Option<String>,
    keychain_error: Option<String>,
    lock_busy_seen: bool,
    notify_sent: bool,
    notify_error: Option<String>,
    exited_cleanly: bool,
}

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

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(target_os = "macos")]
fn trial_dir() -> Option<PathBuf> {
    use objc2_foundation::{NSFileManager, NSString};
    let fm = NSFileManager::defaultManager();
    let gid = NSString::from_str(APP_GROUP);
    let url = fm.containerURLForSecurityApplicationGroupIdentifier(&gid)?;
    let path = url.path()?;
    Some(PathBuf::from(path.to_string()).join("trial"))
}

#[cfg(not(target_os = "macos"))]
fn trial_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".uplook-mas-trial"))
}

#[cfg(target_os = "macos")]
fn sm_agent_status() -> (isize, &'static str) {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;
    unsafe {
        let name = NSString::from_str(AGENT_PLIST);
        let svc: *mut AnyObject =
            msg_send![class!(SMAppService), agentServiceWithPlistName: &*name];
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
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::{NSError, NSString};
    unsafe {
        let name = NSString::from_str(AGENT_PLIST);
        let svc: *mut AnyObject =
            msg_send![class!(SMAppService), agentServiceWithPlistName: &*name];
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
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::{NSError, NSString};
    unsafe {
        let name = NSString::from_str(AGENT_PLIST);
        let svc: *mut AnyObject =
            msg_send![class!(SMAppService), agentServiceWithPlistName: &*name];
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

#[cfg(target_os = "macos")]
fn write_trial_keychain(value: &str) -> Result<(), String> {
    let entry =
        keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT).map_err(|e| e.to_string())?;
    entry.set_password(value).map_err(|e| e.to_string())
}

#[cfg(not(target_os = "macos"))]
fn write_trial_keychain(_value: &str) -> Result<(), String> {
    Err("macOS only".into())
}

#[cfg(target_os = "macos")]
fn delete_trial_keychain() {
    if let Ok(entry) = keyring::Entry::new(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT) {
        let _ = entry.delete_credential();
    }
}

#[cfg(not(target_os = "macos"))]
fn delete_trial_keychain() {}

#[cfg(target_os = "macos")]
fn request_notification_permission() {
    use block2::RcBlock;
    use objc2_foundation::NSError;
    use objc2_user_notifications::{UNAuthorizationOptions, UNUserNotificationCenter};
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let opts = UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound;
    let block = RcBlock::new(|_granted: objc2::runtime::Bool, _err: *mut NSError| {});
    center.requestAuthorizationWithOptions_completionHandler(opts, &block);
}

#[cfg(not(target_os = "macos"))]
fn request_notification_permission() {}

fn read_heartbeat(dir: &Path) -> Option<Heartbeat> {
    let text = fs::read_to_string(dir.join("heartbeat.json")).ok()?;
    serde_json::from_str(&text).ok()
}

fn spawn_local_cookie_server() -> Result<String, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut s = stream;
            let mut buf = [0u8; 2048];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or("");
            if first_line.starts_with("GET /done") {
                let body = "<html><body style='font-family:system-ui;background:#111;color:#eee;padding:40px'><h2>Cookie set.</h2><p>This window should close automatically.</p></body></html>";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nSet-Cookie: {LOCAL_TEST_COOKIE}=sample-only; Path=/; HttpOnly; SameSite=Lax\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
                break;
            } else {
                let body = "<html><body style='font-family:system-ui;background:#111;color:#eee;padding:40px'><h2>Trial B Local Cookie Check</h2><p>Click below to set an HttpOnly test cookie and finish.</p><p><a href='/done' style='color:#8ab4f8;font-size:18px'>Finish local test</a></p></body></html>";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes());
                let _ = s.flush();
            }
        }
    });
    Ok(format!("http://127.0.0.1:{port}/"))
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
            message: "Window closed / cancelled cleanly.".into(),
            ..Default::default()
        },
        code => SignInResult {
            label,
            message: format!("Helper exited unexpectedly (code {code:?})."),
            ..Default::default()
        },
    }
}

/// Trial B Test 1: run wry inside the main app process.
/// On macOS we spawn a second thread only if supported; otherwise we use a modal event loop
/// on the main thread when requested (note: Cocoa requires UI on main thread, so Test 1 opens
/// a wry child webview window attached to the main app process).
struct InProcessSignIn {
    #[allow(dead_code)]
    window: tao::window::Window,
    webview: wry::WebView,
    url_site: String,
    target_cookie: String,
    label: String,
    settled: usize,
    last_check_ms: u64,
}

struct TrialApp {
    trial_dir: Option<PathBuf>,
    last_hb: Option<Heartbeat>,
    prev_pid_before_kill: Option<u32>,
    crashed_and_restarted: Option<bool>,
    expected_keychain: Option<String>,
    lock_hold_file: Option<File>,
    lock_hold_until_ms: u64,
    single_instance_result: Option<(bool, String)>,
    last_message: String,
    signin_rx: Option<Receiver<SignInResult>>,
    signin_results: Vec<SignInResult>,
    in_process: Option<InProcessSignIn>,
}

impl TrialApp {
    fn new() -> Self {
        let dir = trial_dir();
        if let Some(d) = &dir {
            let _ = fs::create_dir_all(d);
        }
        Self {
            trial_dir: dir,
            last_hb: None,
            prev_pid_before_kill: None,
            crashed_and_restarted: None,
            expected_keychain: None,
            lock_hold_file: None,
            lock_hold_until_ms: 0,
            single_instance_result: None,
            last_message: String::new(),
            signin_rx: None,
            signin_results: Vec::new(),
            in_process: None,
        }
    }

    fn open_in_process_webview(&mut self, label: String, url: String) {
        let event_loop = tao::event_loop::EventLoop::new();
        let window = match tao::window::WindowBuilder::new()
            .with_title(&format!("Trial B (In-Process) — {label}"))
            .with_inner_size(tao::dpi::LogicalSize::new(980.0, 700.0))
            .build(&event_loop)
        {
            Ok(w) => w,
            Err(e) => {
                self.signin_results.push(SignInResult {
                    label,
                    message: format!("Could not create window: {e}"),
                    ..Default::default()
                });
                return;
            }
        };
        let builder = wry::WebViewBuilder::new()
            .with_url(&url)
            .with_incognito(true);
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let webview = builder.build(&window).map_err(|e| e.to_string());
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let webview = {
            use tao::platform::unix::WindowExtUnix;
            use wry::WebViewBuilderExtUnix;
            window
                .default_vbox()
                .ok_or_else(|| "window has no container".to_owned())
                .and_then(|v| builder.build_gtk(v).map_err(|e| e.to_string()))
        };
        match webview {
            Ok(wv) => {
                let site = site_of(&url);
                let target_cookie = if site == "127.0.0.1" || site == "localhost" {
                    LOCAL_TEST_COOKIE.to_owned()
                } else {
                    STARLINK_COOKIE.to_owned()
                };
                self.in_process = Some(InProcessSignIn {
                    window,
                    webview: wv,
                    url_site: site,
                    target_cookie,
                    label,
                    settled: 0,
                    last_check_ms: now_ms(),
                });
            }
            Err(e) => {
                self.signin_results.push(SignInResult {
                    label,
                    message: format!("Could not create in-process web view: {e}"),
                    ..Default::default()
                });
            }
        }
    }

    fn poll_in_process(&mut self) {
        let now = now_ms();
        let mut done: Option<SignInResult> = None;
        if let Some(ip) = &mut self.in_process
            && now.saturating_sub(ip.last_check_ms) >= 600
        {
            ip.last_check_ms = now;
            if let Ok(mut cookies) = ip.webview.cookies() {
                cookies.retain(|c| c.domain().is_some_and(|d| within(d, &ip.url_site)));
                let has_target = cookies.iter().any(|c| c.name() == ip.target_cookie);
                if has_target {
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
                            message: "In-process cookie metadata received (values omitted).".into(),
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
        if let Some(res) = done {
            self.in_process = None;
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

        if let Some(dir) = &self.trial_dir {
            self.last_hb = read_heartbeat(dir);
        }
        if self.lock_hold_file.is_some() && now_ms() >= self.lock_hold_until_ms {
            self.lock_hold_file = None;
        }
        if let Some(prev) = self.prev_pid_before_kill
            && let Some(hb) = &self.last_hb
            && hb.pid != prev
            && !hb.exited_cleanly
        {
            self.crashed_and_restarted = Some(true);
        }
        if let Some(rx) = &self.signin_rx
            && let Ok(res) = rx.try_recv()
        {
            self.signin_rx = None;
            self.signin_results.push(res);
        }
        self.poll_in_process();

        let (sm_code, sm_label) = sm_agent_status();
        let hb_age_s = self
            .last_hb
            .as_ref()
            .map(|h| now_ms().saturating_sub(h.last_ms) / 1000);
        let hb_fresh = hb_age_s.is_some_and(|s| s <= 6)
            && self.last_hb.as_ref().is_some_and(|h| !h.exited_cleanly);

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
                    ui.label(RichText::new(format!("Trial folder: {}", dir.display())).color(MUTED).size(11.5));
                } else {
                    ui.label(RichText::new("FAIL: Could not resolve App Group container.").color(RED));
                }
                if !self.last_message.is_empty() {
                    ui.add_space(4.0);
                    ui.label(RichText::new(&self.last_message).color(AMBER));
                }

                ui.separator();
                ui.heading("Trial A — Background Recorder (SMAppService.agent)");
                ui.label(format!("System status: {sm_label} (code {sm_code})"));
                if let Some(hb) = &self.last_hb {
                    ui.label(format!(
                        "Recorder PID: {} | Beats: {} | Last beat: {}s ago | Exited cleanly: {}",
                        hb.pid,
                        hb.count,
                        hb_age_s.unwrap_or(0),
                        hb.exited_cleanly
                    ));
                } else {
                    ui.label("Recorder heartbeat: none yet");
                }

                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Turn on").clicked() {
                        if let Some(dir) = &self.trial_dir {
                            let _ = fs::remove_file(dir.join("stop-flag"));
                        }
                        self.last_message = match sm_agent_register() {
                            Ok(()) => "Registered SMAppService.agent.".into(),
                            Err(e) => format!("Turn on failed: {e}"),
                        };
                    }
                    if ui.button("Turn off").clicked() {
                        if let Some(dir) = &self.trial_dir {
                            let _ = fs::write(dir.join("stop-flag"), "1");
                        }
                        self.last_message = match sm_agent_unregister() {
                            Ok(()) => "Stopped and unregistered SMAppService.agent.".into(),
                            Err(e) => format!("Turn off error: {e}"),
                        };
                    }
                    if ui.button("Force-quit recorder").clicked() {
                        if let Some(hb) = &self.last_hb {
                            self.prev_pid_before_kill = Some(hb.pid);
                            self.crashed_and_restarted = None;
                            let _ = Command::new("/bin/kill")
                                .args(["-9", &hb.pid.to_string()])
                                .status();
                            self.last_message = format!(
                                "Sent kill -9 to PID {}. Waiting for launchd to restart it…",
                                hb.pid
                            );
                        } else {
                            self.last_message = "No running recorder PID yet.".into();
                        }
                    }
                    if ui.button("Test single instance").clicked() {
                        if let Ok(exe) = std::env::current_exe() {
                            let rec = exe.with_file_name("uplook-mas-recorder");
                            match Command::new(rec).status() {
                                Ok(s) => {
                                    let ok = s.success();
                                    self.single_instance_result = Some((
                                        ok,
                                        format!("Second copy exited with {:?} (PID unchanged)", s.code()),
                                    ));
                                }
                                Err(e) => {
                                    self.single_instance_result = Some((false, e.to_string()));
                                }
                            }
                        }
                    }
                    if ui.button("Test shared Keychain").clicked() {
                        let secret = format!("trial-ok-{}", now_ms());
                        match write_trial_keychain(&secret) {
                            Ok(()) => {
                                self.expected_keychain = Some(secret);
                                if let Some(dir) = &self.trial_dir {
                                    let _ = fs::write(dir.join("keychain-request"), "1");
                                }
                                self.last_message = "Wrote trial Keychain item; waiting for recorder to read it…".into();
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
                            self.last_message = "Holding shared lock for 5 seconds; recorder should observe it busy…".into();
                        }
                    }
                    if ui.button("Test Apple notification").clicked() {
                        request_notification_permission();
                        if let Some(dir) = &self.trial_dir {
                            let _ = fs::write(dir.join("notify-request"), "1");
                        }
                        self.last_message = "Requested permission and asked recorder to post one notification.".into();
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
                    if hb_fresh { "Fresh heartbeat" } else { "Not currently ticking" },
                );
                status_row(
                    ui,
                    "Restarts after forced quit",
                    self.crashed_and_restarted,
                    "Click Force-quit recorder while On",
                );
                status_row(
                    ui,
                    "Single instance",
                    self.single_instance_result.as_ref().map(|(ok, _)| *ok),
                    self.single_instance_result
                        .as_ref()
                        .map(|(_, d)| d.as_str())
                        .unwrap_or("Click Test single instance"),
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
                    "Shared Keychain read by recorder",
                    kc_state,
                    self.last_hb
                        .as_ref()
                        .and_then(|h| h.keychain_error.as_deref())
                        .unwrap_or("Click Test shared Keychain"),
                );
                status_row(
                    ui,
                    "Shared file lock observed busy",
                    self.last_hb
                        .as_ref()
                        .and_then(|h| h.lock_busy_seen.then_some(true)),
                    "Click Test shared file lock (hold 5s)",
                );
                status_row(
                    ui,
                    "Apple notification from recorder",
                    self.last_hb.as_ref().and_then(|h| {
                        if h.notify_sent {
                            Some(true)
                        } else if h.notify_error.is_some() {
                            Some(false)
                        } else {
                            None
                        }
                    }),
                    self.last_hb
                        .as_ref()
                        .and_then(|h| h.notify_error.as_deref())
                        .unwrap_or("Click Test Apple notification"),
                );
                if sm_code == 2 && hb_fresh {
                    status_row(
                        ui,
                        "Stopped when turned off in System Settings",
                        Some(false),
                        "Still ticking while disabled in System Settings (thread 848726)!",
                    );
                } else if sm_code == 2 && !hb_fresh {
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
                    if ui.button("Test 1 (In-process) — Local cookie").clicked() {
                        match spawn_local_cookie_server() {
                            Ok(url) => self.open_in_process_webview("Test 1: Local".into(), url),
                            Err(e) => self.last_message = format!("Local server failed: {e}"),
                        }
                    }
                    if ui.button("Test 1 (In-process) — Starlink").clicked() {
                        self.open_in_process_webview("Test 1: Starlink".into(), STARLINK_URL.into());
                    }
                    if ui.button("Test 2 (Helper) — Local cookie").clicked() {
                        if self.signin_rx.is_none() {
                            match spawn_local_cookie_server() {
                                Ok(url) => {
                                    let (tx, rx) = channel();
                                    self.signin_rx = Some(rx);
                                    std::thread::spawn(move || {
                                        let _ = tx.send(run_helper_signin("Test 2: Local".into(), url));
                                    });
                                }
                                Err(e) => self.last_message = format!("Local server failed: {e}"),
                            }
                        }
                    }
                    if ui.button("Test 2 (Helper) — Starlink").clicked() {
                        if self.signin_rx.is_none() {
                            let (tx, rx) = channel();
                            self.signin_rx = Some(rx);
                            std::thread::spawn(move || {
                                let _ = tx.send(run_helper_signin(
                                    "Test 2: Starlink".into(),
                                    STARLINK_URL.into(),
                                ));
                            });
                        }
                    }
                    if self.in_process.is_some() && ui.button("Close Test 1 window").clicked() {
                        self.in_process = None;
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
                    delete_trial_keychain();
                    if let Some(dir) = &self.trial_dir {
                        let _ = fs::remove_dir_all(dir);
                        let _ = fs::create_dir_all(dir);
                    }
                    self.last_hb = None;
                    self.prev_pid_before_kill = None;
                    self.crashed_and_restarted = None;
                    self.expected_keychain = None;
                    self.single_instance_result = None;
                    self.signin_results.clear();
                    self.last_message = "Deleted trial files, trial Keychain item, and unregistered agent.".into();
                }
            });
        });
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([860.0, 740.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Uplook Trials",
        options,
        Box::new(|_cc| Ok(Box::new(TrialApp::new()))),
    )
}
