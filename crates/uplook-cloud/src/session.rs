use chrono::{DateTime, Utc};

pub(crate) fn wipe_bytes(bytes: &mut [u8]) {
    for b in bytes {
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

pub(crate) fn wipe_string(s: &mut String) {
    // SAFETY: Writing zero bytes preserves valid UTF-8.
    unsafe { wipe_bytes(s.as_bytes_mut()) };
    s.clear();
}

/// The session's cookies. Deliberately not `Debug` or `Display`: the values are a
/// live login.
#[derive(Clone, PartialEq, Eq)]
pub struct Session(Vec<(String, String)>);

impl Drop for Session {
    fn drop(&mut self) {
        for (name, value) in &mut self.0 {
            wipe_string(name);
            wipe_string(value);
        }
    }
}

/// The durable half of a login. Without it no fresh token can be had.
const SSO: &str = "Starlink.Com.Sso";

impl Session {
    pub fn new(cookies: Vec<(String, String)>) -> Self {
        let mut session = Self(Vec::new());
        for (name, value) in cookies {
            session.set(name, value);
        }
        session
    }

    pub(crate) fn pairs(&self) -> &[(String, String)] {
        &self.0
    }

    pub fn cookie_count(&self) -> usize {
        self.0.len()
    }

    pub fn is_signed_in(&self) -> bool {
        self.0.iter().any(|(name, _)| name == SSO)
    }

    pub(crate) fn header(&self) -> String {
        let pairs: Vec<_> = self
            .0
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        pairs.join("; ")
    }

    fn set(&mut self, name: String, value: String) {
        match self.0.iter_mut().find(|(held, _)| *held == name) {
            Some((_, held)) => {
                wipe_string(held);
                *held = value;
            }
            None => self.0.push((name, value)),
        }
    }

    /// Apply a reply's `Set-Cookie` lines as a browser would: replace, add, or drop
    /// what has expired. Starlink splits a long token over several cookies, so all
    /// of them have to be taken together.
    pub(crate) fn merge<'a>(&mut self, lines: impl Iterator<Item = &'a str>, now: DateTime<Utc>) {
        for line in lines {
            let mut parts = line.split(';');
            let Some((name, value)) = parts.next().and_then(|pair| pair.split_once('=')) else {
                continue;
            };
            let (name, value) = (name.trim(), value.trim());
            if name.is_empty() {
                continue;
            }
            if expired(parts, now) {
                for (held_name, held_value) in &mut self.0 {
                    if held_name == name {
                        wipe_string(held_value);
                    }
                }
                self.0.retain(|(held, _)| held != name);
            } else {
                self.set(name.to_owned(), value.to_owned());
            }
        }
    }
}

fn expired<'a>(attributes: impl Iterator<Item = &'a str>, now: DateTime<Utc>) -> bool {
    let mut past = false;
    for (key, value) in attributes.filter_map(|attribute| attribute.split_once('=')) {
        match key.trim().to_ascii_lowercase().as_str() {
            // Max-Age outranks Expires.
            "max-age" => {
                return value
                    .trim()
                    .parse::<f64>()
                    .is_ok_and(|seconds| seconds <= 0.0);
            }
            "expires" => {
                // Both "01 Jan 1970" and "01-Jan-1970" are in use.
                let date = value.trim().replace('-', " ");
                past = DateTime::parse_from_rfc2822(&date).is_ok_and(|at| at <= now);
            }
            _ => {}
        }
    }
    past
}
