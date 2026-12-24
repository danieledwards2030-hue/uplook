//! Has the system start the recorder at login and keep it going.

use crate::record::is_running;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// The argument that makes the app record instead of opening a window.
pub const ARGUMENT: &str = "--record";
const LABEL: &str = "uplook.recorder";

/// macOS keeps it running. Linux starts it at login. Elsewhere it is not set up yet.
pub const SUPPORTED: bool = cfg!(any(target_os = "macos", target_os = "linux"));

fn off_file(folder: &Path) -> PathBuf {
    folder.join("recording-off")
}

/// The user's own choice. On until they turn it off.
pub fn is_off(folder: &Path) -> bool {
    off_file(folder).exists()
}

/// Start it now and at every login.
pub fn turn_on(folder: &Path) -> Result<(), String> {
    unmark_off(folder);
    let app = std::env::current_exe().map_err(|error| error.to_string())?;
    if cfg!(target_os = "macos") {
        start_with_launchd(&app)
    } else if cfg!(target_os = "linux") {
        start_with_desktop(&app, folder)
    } else {
        Err("Recording in the background is not set up for this system yet.".into())
    }
}

/// Stop it, and keep it stopped.
pub fn turn_off(folder: &Path) -> Result<(), String> {
    mark_off(folder)?;
    remove();
    Ok(())
}

pub(crate) fn mark_off(folder: &Path) -> Result<(), String> {
    fs::write(off_file(folder), "").map_err(|error| error.to_string())
}

pub(crate) fn unmark_off(folder: &Path) {
    let _ = fs::remove_file(off_file(folder));
}

/// Stop it until the next sign-in.
pub fn remove() {
    remove_entry(LABEL);
}

pub(crate) fn remove_entry(label: &str) {
    if cfg!(target_os = "macos")
        && let Ok(domain) = domain()
    {
        let _ = launchctl(&["bootout", &format!("{domain}/{label}")]);
    }
    if let Some(entry) = entry(label) {
        let _ = fs::remove_file(entry);
    }
}

fn entry(label: &str) -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        Some(dirs::home_dir()?.join(format!("Library/LaunchAgents/{label}.plist")))
    } else {
        Some(dirs::config_dir()?.join(format!("autostart/{label}.desktop")))
    }
}

/// Writes the entry the system reads at login.
fn write_entry(content: &str) -> Result<PathBuf, String> {
    let entry = entry(LABEL).ok_or("this system names no home folder")?;
    let folder = entry.parent().expect("it is inside a folder");
    fs::create_dir_all(folder)
        .and_then(|()| fs::write(&entry, content))
        .map_err(|error| error.to_string())?;
    Ok(entry)
}

fn launchctl(arguments: &[&str]) -> Result<bool, String> {
    let run = Command::new("/bin/launchctl")
        .args(arguments)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    run.map(|status| status.success())
        .map_err(|error| error.to_string())
}

fn domain() -> Result<String, String> {
    let id = Command::new("/usr/bin/id").arg("-u").output();
    let id = id.map_err(|error| error.to_string())?.stdout;
    Ok(format!("gui/{}", String::from_utf8_lossy(&id).trim()))
}

fn service() -> Result<String, String> {
    Ok(format!("{}/{LABEL}", domain()?))
}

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

fn start_with_desktop(app: &Path, folder: &Path) -> Result<(), String> {
    let quoted = app.display().to_string().replace('\\', "\\\\");
    let quoted = quoted.replace('"', "\\\"").replace('%', "%%");
    write_entry(&format!(
        "[Desktop Entry]\nType=Application\nName=Uplook recorder\nExec=\"{quoted}\" {ARGUMENT}\n"
    ))?;
    if !is_running(folder) {
        let start = Command::new(app)
            .arg(ARGUMENT)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let mut child = start.map_err(|error| error.to_string())?;
        std::thread::spawn(move || child.wait());
    }
    Ok(())
}
