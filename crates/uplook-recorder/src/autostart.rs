//! Has the system start the recorder at login and keep it going.
//! - Mac App Store builds (`app-store` on macOS): uses `SMAppService.agent` for the bundled
//!   `UplookRecorder.app` inside `Contents/Library/LoginItems/`, OFF until the user turns it on.
//! - Standard builds: uses a LaunchAgent plist on macOS, a desktop entry on Linux, or the
//!   user's `Run` registry key on Windows.

#[cfg(all(feature = "app-store", not(target_os = "macos")))]
compile_error!("The `app-store` feature is supported on macOS only.");

#[cfg(all(not(target_os = "macos"), not(feature = "app-store")))]
use crate::record::is_running;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(not(all(target_os = "macos", feature = "app-store")))]
use std::process::{Command, Stdio};
#[cfg(any(windows, all(target_os = "macos", not(feature = "app-store"))))]
use std::time::Duration;

/// The argument that makes the app record instead of opening a window.
pub const ARGUMENT: &str = "--record";
#[cfg(not(all(target_os = "macos", feature = "app-store")))]
const LABEL: &str = "uplook.recorder";

#[cfg(all(target_os = "macos", feature = "app-store"))]
const AGENT_PLIST: &str = "net.etherealpulse.uplook.recorder.plist";
#[cfg(all(target_os = "macos", feature = "app-store"))]
const ON_FILE: &str = "recording-on";
const STOP_FLAG: &str = "stop-flag";
/// What Windows starts for this user at sign-in.
#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

#[cfg(all(target_os = "macos", feature = "app-store"))]
const SM_STATUS_ENABLED: isize = 1;
#[cfg(all(target_os = "macos", feature = "app-store"))]
const SM_STATUS_REQUIRES_APPROVAL: isize = 2;
#[cfg(all(target_os = "macos", feature = "app-store"))]
const SM_ERROR_LAUNCH_DENIED_BY_USER: isize = 11;
#[cfg(all(target_os = "macos", feature = "app-store"))]
const SM_ERROR_ALREADY_REGISTERED: isize = 12;

#[cfg(all(target_os = "macos", feature = "app-store"))]
const SYSTEM_SETTINGS_DISABLED_MSG: &str = "Background recording is turned off in System Settings (General → Login Items). Turn it back on there to resume.";

/// macOS keeps it running. Linux and Windows start it at login. Elsewhere it is not set up.
pub const SUPPORTED: bool = cfg!(any(target_os = "macos", target_os = "linux", windows));

fn off_file(folder: &Path) -> PathBuf {
    folder.join("recording-off")
}

#[cfg(all(target_os = "macos", feature = "app-store"))]
fn on_file(folder: &Path) -> PathBuf {
    folder.join(ON_FILE)
}

pub fn stop_flag_path(folder: &Path) -> PathBuf {
    folder.join(STOP_FLAG)
}

#[cfg(all(target_os = "macos", feature = "app-store"))]
#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

#[cfg(all(target_os = "macos", feature = "app-store"))]
enum RegisterErr {
    NeedsApproval(String),
    Other(String),
}

#[cfg(all(target_os = "macos", feature = "app-store"))]
static SM_STATUS: std::sync::Mutex<Option<(std::time::Instant, Option<isize>)>> =
    std::sync::Mutex::new(None);

/// For screens that ask on every frame: macOS answers from another process.
#[cfg(all(target_os = "macos", feature = "app-store"))]
fn sm_agent_status_lately() -> Option<isize> {
    const FRESH: std::time::Duration = std::time::Duration::from_secs(2);
    let mut held = SM_STATUS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, status)) = *held
        && at.elapsed() < FRESH
    {
        return status;
    }
    let status = sm_agent_status();
    *held = Some((std::time::Instant::now(), status));
    status
}

#[cfg(all(target_os = "macos", feature = "app-store"))]
fn forget_sm_agent_status() {
    *SM_STATUS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

#[cfg(all(target_os = "macos", feature = "app-store"))]
fn sm_agent_status() -> Option<isize> {
    use objc2::msg_send;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSString;

    autoreleasepool(|_| {
        let cls = AnyClass::get(c"SMAppService")?;
        unsafe {
            let name = NSString::from_str(AGENT_PLIST);
            let svc: Option<Retained<AnyObject>> =
                msg_send![cls, agentServiceWithPlistName: &*name];
            let svc = svc?;
            Some(msg_send![&svc, status])
        }
    })
}

#[cfg(all(target_os = "macos", feature = "app-store"))]
fn sm_agent_register() -> Result<(), RegisterErr> {
    use objc2::msg_send;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSError, NSString};

    // Check status first so already-enabled agents succeed without calling register()
    // and System Settings switch-offs are never overridden.
    match sm_agent_status() {
        Some(SM_STATUS_ENABLED) => return Ok(()),
        Some(SM_STATUS_REQUIRES_APPROVAL) => {
            return Err(RegisterErr::NeedsApproval(
                SYSTEM_SETTINGS_DISABLED_MSG.into(),
            ));
        }
        _ => {}
    }

    autoreleasepool(|_| {
        let cls = AnyClass::get(c"SMAppService")
            .ok_or_else(|| RegisterErr::Other("ServiceManagement is not available.".into()))?;
        unsafe {
            let name = NSString::from_str(AGENT_PLIST);
            let svc: Option<Retained<AnyObject>> =
                msg_send![cls, agentServiceWithPlistName: &*name];
            let svc = svc.ok_or_else(|| {
                RegisterErr::Other("macOS could not find the background recorder service.".into())
            })?;
            let mut err: *mut NSError = std::ptr::null_mut();
            let ok: bool = msg_send![&svc, registerAndReturnError: &mut err];
            if ok {
                Ok(())
            } else if !err.is_null() {
                let code = (*err).code();
                if code == SM_ERROR_ALREADY_REGISTERED {
                    Ok(())
                } else if code == SM_ERROR_LAUNCH_DENIED_BY_USER {
                    Err(RegisterErr::NeedsApproval(
                        SYSTEM_SETTINGS_DISABLED_MSG.into(),
                    ))
                } else {
                    Err(RegisterErr::Other(
                        (*err).localizedDescription().to_string(),
                    ))
                }
            } else {
                Err(RegisterErr::Other(
                    "macOS could not enable the background recorder.".into(),
                ))
            }
        }
    })
}

#[cfg(all(target_os = "macos", feature = "app-store"))]
fn sm_agent_unregister() -> Result<(), String> {
    use objc2::msg_send;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::{NSError, NSString};

    autoreleasepool(|_| {
        let cls = AnyClass::get(c"SMAppService").ok_or("ServiceManagement is not available.")?;
        unsafe {
            let name = NSString::from_str(AGENT_PLIST);
            let svc: Option<Retained<AnyObject>> =
                msg_send![cls, agentServiceWithPlistName: &*name];
            let svc = svc.ok_or("macOS could not find the background recorder service.")?;
            let mut err: *mut NSError = std::ptr::null_mut();
            let ok: bool = msg_send![&svc, unregisterAndReturnError: &mut err];
            if ok {
                Ok(())
            } else if !err.is_null() {
                Err((*err).localizedDescription().to_string())
            } else {
                Err("macOS could not disable the background recorder.".into())
            }
        }
    })
}

/// File-only check for the user's choice inside Uplook.
/// The background recorder MUST use this instead of `is_off` because `SMAppService`
/// looks up the LaunchAgent plist inside the calling bundle, not `UplookRecorder.app`.
pub fn is_off_by_files(folder: &Path) -> bool {
    #[cfg(all(target_os = "macos", feature = "app-store"))]
    {
        !on_file(folder).exists() || off_file(folder).exists()
    }
    #[cfg(not(all(target_os = "macos", feature = "app-store")))]
    {
        off_file(folder).exists()
    }
}

/// True in the main app when the user turned recording on in Uplook,
/// but macOS System Settings (Login Items) currently requires approval / has it switched off.
pub fn disabled_in_system_settings(folder: &Path) -> bool {
    #[cfg(all(target_os = "macos", feature = "app-store"))]
    {
        on_file(folder).exists()
            && !off_file(folder).exists()
            && sm_agent_status_lately() == Some(SM_STATUS_REQUIRES_APPROVAL)
    }
    #[cfg(not(all(target_os = "macos", feature = "app-store")))]
    {
        let _ = folder;
        false
    }
}

/// The user's own choice (for the main app only).
/// - Mac App Store builds: OFF until the user explicitly turns it on, and off if unregistered
///   or switched off in System Settings.
/// - Standard builds: ON until the user turns it off.
pub fn is_off(folder: &Path) -> bool {
    #[cfg(all(target_os = "macos", feature = "app-store"))]
    {
        if is_off_by_files(folder) {
            return true;
        }
        matches!(
            sm_agent_status_lately(),
            Some(0) | Some(SM_STATUS_REQUIRES_APPROVAL)
        )
    }
    #[cfg(not(all(target_os = "macos", feature = "app-store")))]
    {
        // Where there is no recorder, nothing may read as if one were running.
        !SUPPORTED || off_file(folder).exists()
    }
}

/// Start it now and at every login.
pub fn turn_on(folder: &Path) -> Result<(), String> {
    if !crate::migrate::is_setup_complete(folder) {
        return Err(
            "Finish moving your data or choose Start fresh before turning on background recording."
                .into(),
        );
    }
    unmark_off(folder);
    let _ = fs::remove_file(stop_flag_path(folder));
    #[cfg(all(target_os = "macos", feature = "app-store"))]
    {
        let had_on = on_file(folder).exists();
        if !had_on {
            fs::write(on_file(folder), "").map_err(|error| error.to_string())?;
        }
        let registered = sm_agent_register();
        forget_sm_agent_status();
        match registered {
            Ok(()) => Ok(()),
            Err(RegisterErr::NeedsApproval(msg)) => Err(msg),
            Err(RegisterErr::Other(err)) => {
                if !had_on {
                    let _ = fs::remove_file(on_file(folder));
                }
                Err(err)
            }
        }
    }
    #[cfg(not(all(target_os = "macos", feature = "app-store")))]
    {
        let app = std::env::current_exe().map_err(|error| error.to_string())?;
        #[cfg(target_os = "macos")]
        {
            let _ = folder;
            start_with_launchd(&app)
        }
        #[cfg(target_os = "linux")]
        {
            start_with_desktop(&app, folder)
        }
        #[cfg(windows)]
        {
            start_with_registry(&app, folder)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
        {
            let _ = (app, folder);
            Err("Recording in the background is not set up for this system yet.".into())
        }
    }
}

/// Stop it, and keep it stopped.
pub fn turn_off(folder: &Path) -> Result<(), String> {
    mark_off(folder)?;
    let _ = fs::write(stop_flag_path(folder), "");
    #[cfg(all(target_os = "macos", feature = "app-store"))]
    {
        let _ = fs::remove_file(on_file(folder));
        let done = sm_agent_unregister();
        forget_sm_agent_status();
        done
    }
    #[cfg(not(all(target_os = "macos", feature = "app-store")))]
    {
        remove();
        Ok(())
    }
}

pub(crate) fn mark_off(folder: &Path) -> Result<(), String> {
    fs::write(off_file(folder), "").map_err(|error| error.to_string())
}

pub(crate) fn unmark_off(folder: &Path) {
    let _ = fs::remove_file(off_file(folder));
}

/// Stop it until the next sign-in.
pub fn remove() {
    #[cfg(all(target_os = "macos", feature = "app-store"))]
    {
        let _ = sm_agent_unregister();
        forget_sm_agent_status();
    }
    #[cfg(not(all(target_os = "macos", feature = "app-store")))]
    {
        remove_entry(LABEL);
        #[cfg(any(target_os = "linux", windows))]
        if let Ok(folder) = crate::folder()
            && is_running(&folder)
        {
            let _ = fs::write(stop_flag_path(&folder), "");
        }
    }
}

#[cfg(not(all(target_os = "macos", feature = "app-store")))]
pub(crate) fn remove_entry(label: &str) {
    #[cfg(windows)]
    crate::windows_registry::remove(RUN_KEY, label);
    #[cfg(unix)]
    {
        if cfg!(target_os = "macos")
            && let Ok(domain) = domain()
        {
            let _ = launchctl(&["bootout", &format!("{domain}/{label}")]);
        }
        if let Some(entry) = entry(label) {
            let _ = fs::remove_file(entry);
        }
    }
}

#[cfg(all(unix, not(all(target_os = "macos", feature = "app-store"))))]
fn entry(label: &str) -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        Some(dirs::home_dir()?.join(format!("Library/LaunchAgents/{label}.plist")))
    } else {
        Some(dirs::config_dir()?.join(format!("autostart/{label}.desktop")))
    }
}

/// Writes the entry the system reads at login.
#[cfg(all(unix, not(all(target_os = "macos", feature = "app-store"))))]
fn write_entry(content: &str) -> Result<PathBuf, String> {
    let entry = entry(LABEL).ok_or("this system names no home folder")?;
    let folder = entry.parent().expect("it is inside a folder");
    fs::create_dir_all(folder)
        .and_then(|()| fs::write(&entry, content))
        .map_err(|error| error.to_string())?;
    Ok(entry)
}

#[cfg(all(unix, not(all(target_os = "macos", feature = "app-store"))))]
fn launchctl(arguments: &[&str]) -> Result<bool, String> {
    let run = Command::new("/bin/launchctl")
        .args(arguments)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    run.map(|status| status.success())
        .map_err(|error| error.to_string())
}

#[cfg(all(unix, not(all(target_os = "macos", feature = "app-store"))))]
fn domain() -> Result<String, String> {
    let id = Command::new("/usr/bin/id").arg("-u").output();
    let id = id.map_err(|error| error.to_string())?.stdout;
    Ok(format!("gui/{}", String::from_utf8_lossy(&id).trim()))
}

#[cfg(all(target_os = "macos", not(feature = "app-store")))]
fn service() -> Result<String, String> {
    Ok(format!("{}/{LABEL}", domain()?))
}

#[cfg(all(target_os = "macos", not(feature = "app-store")))]
fn plist(app: &Path) -> String {
    let app = app.display().to_string();
    let app = app
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    // Started again after a crash or an update, but not once it has chosen to stop.
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array><string>{app}</string><string>{ARGUMENT}</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>60</integer>
</dict>
</plist>
"#
    )
}

#[cfg(all(target_os = "macos", not(feature = "app-store")))]
fn start_with_launchd(app: &Path) -> Result<(), String> {
    let (domain, service) = (domain()?, service()?);
    let wanted = plist(app);
    let known = entry(LABEL)
        .and_then(|entry| fs::read_to_string(entry).ok())
        .is_some_and(|content| content == wanted);
    if known && launchctl(&["print", &service])? {
        // Starts it if it has stopped. Does nothing if it is running.
        launchctl(&["kickstart", &service])?;
        return Ok(());
    }
    let _ = launchctl(&["bootout", &service]);
    let entry = write_entry(&wanted)?;
    let entry = entry.display().to_string();
    // The last one can take a moment to go.
    for _ in 0..10 {
        if launchctl(&["bootstrap", &domain, &entry])? {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err("macOS did not accept the background recorder.".into())
}

#[cfg(all(target_os = "linux", not(feature = "app-store")))]
fn start_with_desktop(app: &Path, folder: &Path) -> Result<(), String> {
    let raw = app.display().to_string();
    if raw.chars().any(char::is_control) {
        return Err("App path contains unsupported control characters.".into());
    }
    let mut arg_escaped = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' | '"' | '$' | '`' => {
                arg_escaped.push('\\');
                arg_escaped.push(ch);
            }
            '%' => arg_escaped.push_str("%%"),
            _ => arg_escaped.push(ch),
        }
    }
    let mut quoted = String::with_capacity(arg_escaped.len());
    for ch in arg_escaped.chars() {
        if ch == '\\' {
            quoted.push_str("\\\\");
        } else {
            quoted.push(ch);
        }
    }
    write_entry(&format!(
        "[Desktop Entry]\nType=Application\nName=Uplook recorder\nExec=\"{quoted}\" {ARGUMENT}\n"
    ))?;
    if !is_running(folder) {
        start(app)?;
    }
    Ok(())
}

#[cfg(all(not(target_os = "macos"), not(feature = "app-store")))]
fn start(app: &Path) -> Result<(), String> {
    let started = Command::new(app)
        .arg(ARGUMENT)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let mut child = started.map_err(|error| error.to_string())?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Windows cannot replace a program while it runs, so a new version is usually opened from
/// another folder. The recorder of the old one then makes way for this one's.
#[cfg(windows)]
fn start_with_registry(app: &Path, folder: &Path) -> Result<(), String> {
    use crate::windows_registry::{get, set};
    let wanted = format!("\"{}\" {ARGUMENT}", app.display());
    let moved = get(RUN_KEY, LABEL).is_some_and(|known| known != wanted);
    set(RUN_KEY, LABEL, &wanted)?;
    if !is_running(folder) {
        let _ = fs::remove_file(stop_flag_path(folder));
        return start(app);
    }
    if moved {
        let target = app.to_string_lossy();
        fs::write(stop_flag_path(folder), target.as_bytes()).map_err(|error| error.to_string())?;
        // Spawn the replacement immediately; it waits up to 60s for the old recorder
        // to honor stop-flag and release recorder.lock, even if the GUI exits first.
        start(app)?;
    }
    Ok(())
}
