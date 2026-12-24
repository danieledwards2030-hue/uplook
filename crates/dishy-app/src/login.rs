//! Signing in, staying signed in, and the recorder that depends on it.

use dishy_cloud::{Session, Vault, signin, vault};
use dishy_recorder::autostart;
use std::sync::mpsc::{Receiver, channel};

pub struct Login {
    pub session: Session,
    /// None where the system has no keychain to keep it in.
    pub vault: Option<Vault>,
    /// What did not work, for the user to read.
    pub problem: Option<String>,
}

/// `Ok(None)` when nobody signed in.
pub type Outcome = Result<Option<Login>, String>;

fn in_background(
    work: impl FnOnce() -> Outcome + Send + 'static,
    wake: impl Fn() + Send + 'static,
) -> Receiver<Outcome> {
    let (send, outcome) = channel();
    std::thread::spawn(move || {
        let _ = send.send(work());
        wake();
    });
    outcome
}

/// Take up the login kept from last time, if there is one.
pub fn resume(wake: impl Fn() + Send + 'static) -> Option<Receiver<Outcome>> {
    let folder = dishy_recorder::folder().ok()?;
    if !vault::holds_login(&folder) {
        return None;
    }
    let work = move || {
        let vault = Vault::open(&folder)?;
        let session = vault.load().ok_or("Your saved login could not be read.")?;
        Ok(Some(Login {
            session,
            vault: Some(vault),
            problem: record(),
        }))
    };
    Some(in_background(work, wake))
}

pub fn sign_in(wake: impl Fn() + Send + 'static) -> Receiver<Outcome> {
    let work = || {
        let Some(session) = signin::run()? else {
            return Ok(None);
        };
        let kept = dishy_recorder::folder().and_then(|folder| {
            let vault = Vault::open(&folder)?;
            vault.save(&session)?;
            Ok(vault)
        });
        Ok(Some(match kept {
            Ok(vault) => Login {
                session,
                vault: Some(vault),
                problem: record(),
            },
            Err(error) => Login {
                session,
                vault: None,
                problem: Some(format!(
                    "Your login could not be saved, so nothing is recorded in the background: {error}"
                )),
            },
        }))
    };
    in_background(work, wake)
}

/// Makes sure the recorder runs, unless the user has turned it off.
fn record() -> Option<String> {
    let folder = dishy_recorder::folder().ok()?;
    if !autostart::SUPPORTED || autostart::is_off(&folder) {
        return None;
    }
    autostart::turn_on(&folder)
        .err()
        .map(|error| format!("Recording could not start: {error}"))
}

/// Forget the login everywhere on this computer. The history stays.
pub fn sign_out() {
    std::thread::spawn(|| {
        if let Ok(folder) = dishy_recorder::folder() {
            vault::forget(&folder);
        }
        autostart::remove();
    });
}
