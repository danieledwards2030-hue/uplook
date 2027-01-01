//! Runs the sign-in helper and reads the session it hands back over a pipe.

use crate::Session;
use crate::session::wipe_string;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::Duration;

#[cfg(windows)]
struct TempDataDir(std::path::PathBuf);

#[cfg(windows)]
impl TempDataDir {
    fn create() -> Result<Self, String> {
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};
        let base = std::env::temp_dir();
        for _ in 0..16 {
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
            match std::fs::create_dir(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("could not create temporary sign-in folder: {e}")),
            }
        }
        Err("could not create a unique temporary sign-in folder".into())
    }
}

#[cfg(windows)]
impl Drop for TempDataDir {
    fn drop(&mut self) {
        for attempt in 0..10 {
            if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                break;
            }
            if attempt < 9 {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// `Ok(None)` when the user closed the window or the sign-in was cancelled.
pub type Outcome = Result<Option<Session>, String>;

/// Open the window and wait for it.
pub fn run() -> Outcome {
    run_cancellable(|| false)
}

/// Open the window and wait for it, terminating the helper if `is_cancelled()` becomes true.
pub fn run_cancellable(is_cancelled: impl Fn() -> bool) -> Outcome {
    let helper = std::env::current_exe()
        .map_err(|error| error.to_string())?
        .with_file_name(format!("uplook-signin{}", std::env::consts::EXE_SUFFIX));
    let mut cmd = Command::new(helper);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped());
    #[cfg(windows)]
    let _temp_dir = {
        let dir = TempDataDir::create()?;
        cmd.env("UPLOOK_SIGNIN_DATA_DIR", &dir.0);
        dir
    };
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
    let mut child = cmd
        .spawn()
        .map_err(|error| format!("could not open the sign-in window: {error}"))?;
    let (tx, rx) = channel();
    if let Some(mut pipe) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut line = String::new();
            let res = match pipe.read_to_string(&mut line) {
                Ok(_) => Ok(line),
                Err(error) => {
                    wipe_string(&mut line);
                    Err(error.to_string())
                }
            };
            let _ = tx.send(res);
        });
    } else {
        let _ = tx.send(Ok(String::new()));
    }
    let status = loop {
        if is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            if let Ok(Ok(mut stale)) = rx.try_recv() {
                wipe_string(&mut stale);
            }
            return Ok(None);
        }
        match child.try_wait().map_err(|error| error.to_string())? {
            Some(status) => break status,
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    let mut line = rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "the sign-in window stopped unexpectedly".to_owned())??;
    let outcome = match status.code() {
        Some(0) => serde_json::from_str(&line)
            .map(|pairs| Some(Session::new(pairs)))
            .map_err(|_| "the sign-in window sent something unreadable".into()),
        Some(1) => Ok(None),
        _ => Err("the sign-in window stopped unexpectedly".into()),
    };
    wipe_string(&mut line);
    outcome
}
