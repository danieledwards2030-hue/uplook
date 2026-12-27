//! Signing in, staying signed in, and the recorder that depends on it.

use std::sync::mpsc::{Receiver, channel};
#[cfg(not(target_os = "macos"))]
use uplook_cloud::signin;
use uplook_cloud::{Session, Vault, vault};
use uplook_recorder::autostart;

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
    let folder = uplook_recorder::folder().ok()?;
    if !vault::holds_login(&folder) {
        return None;
    }
    let work = move || {
        let vault = Vault::open(&folder)?;
        let Some(session) = vault.load()? else {
            return Ok(None);
        };
        Ok(Some(Login {
            session,
            vault: Some(vault),
            problem: record(),
        }))
    };
    Some(in_background(work, wake))
}

/// Save a session returned by the sign-in window and start recording if enabled.
#[cfg(target_os = "macos")]
pub fn finish_sign_in(session: Session, wake: impl Fn() + Send + 'static) -> Receiver<Outcome> {
    let work = move || {
        let kept = uplook_recorder::folder().and_then(|folder| {
            let vault = Vault::open(&folder)?;
            vault.keep(&session)?;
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

#[cfg(not(target_os = "macos"))]
pub fn sign_in(wake: impl Fn() + Send + 'static) -> Receiver<Outcome> {
    let work = || {
        let Some(session) = signin::run()? else {
            return Ok(None);
        };
        let kept = uplook_recorder::folder().and_then(|folder| {
            let vault = Vault::open(&folder)?;
            vault.keep(&session)?;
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

/// Makes sure the recorder runs, unless the user has turned it off in Uplook
/// or disabled it in System Settings (which Uplook never overrides).
fn record() -> Option<String> {
    let folder = uplook_recorder::folder().ok()?;
    if !autostart::SUPPORTED
        || !uplook_recorder::migrate::is_setup_complete(&folder)
        || autostart::is_off_by_files(&folder)
    {
        return None;
    }
    if autostart::disabled_in_system_settings(&folder) {
        return Some(
            "Background recording is turned off in System Settings (General → Login Items). \
             Turn it back on there to resume."
                .into(),
        );
    }
    autostart::turn_on(&folder)
        .err()
        .map(|error| format!("Recording could not start: {error}"))
}

/// Forget the login everywhere on this computer. The history stays.
pub fn sign_out() {
    std::thread::spawn(|| {
        if let Ok(folder) = uplook_recorder::folder() {
            vault::forget(&folder);
        }
        autostart::remove();
    });
}
