//! Runs the sign-in helper and reads the session it hands back over a pipe.

use crate::Session;
use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::Duration;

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
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000);
    let mut child = cmd
        .spawn()
        .map_err(|error| format!("could not open the sign-in window: {error}"))?;
    let (tx, rx) = channel();
    if let Some(mut pipe) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut line = String::new();
            let res = pipe
                .read_to_string(&mut line)
                .map(|_| line)
                .map_err(|error| error.to_string());
            let _ = tx.send(res);
        });
    } else {
        let _ = tx.send(Ok(String::new()));
    }
    let status = loop {
        if is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        match child.try_wait().map_err(|error| error.to_string())? {
            Some(status) => break status,
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    let line = rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "the sign-in window stopped unexpectedly".to_owned())??;
    match status.code() {
        Some(0) => serde_json::from_str(&line)
            .map(|pairs| Some(Session::new(pairs)))
            .map_err(|_| "the sign-in window sent something unreadable".into()),
        Some(1) => Ok(None),
        _ => Err("the sign-in window stopped unexpectedly".into()),
    }
}
