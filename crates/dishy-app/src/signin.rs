//! Runs the sign-in helper and reads the session it hands back over a pipe.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, channel};

/// Cookie names and values. Deliberately not `Debug`: the values are a live session.
pub struct Session(Vec<(String, String)>);

impl Session {
    pub fn cookie_count(&self) -> usize {
        self.0.len()
    }
}

/// `Ok(None)` when the user closed the window.
pub type Outcome = Result<Option<Session>, String>;

fn run() -> Outcome {
    let helper = std::env::current_exe()
        .map_err(|error| error.to_string())?
        .with_file_name(format!("dishy-signin{}", std::env::consts::EXE_SUFFIX));
    let mut child = Command::new(helper)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not open the sign-in window: {error}"))?;
    let mut line = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        pipe.read_to_string(&mut line)
            .map_err(|error| error.to_string())?;
    }
    match child.wait().map_err(|error| error.to_string())?.code() {
        Some(0) => serde_json::from_str(&line)
            .map(|pairs| Some(Session(pairs)))
            .map_err(|_| "the sign-in window sent something unreadable".into()),
        Some(1) => Ok(None),
        _ => Err("the sign-in window stopped unexpectedly".into()),
    }
}

pub fn start(wake: impl Fn() + Send + 'static) -> Receiver<Outcome> {
    let (send, outcome) = channel();
    std::thread::spawn(move || {
        let _ = send.send(run());
        wake();
    });
    outcome
}
