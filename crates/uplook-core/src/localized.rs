//! Refusals that reach the person, and the languages they can read them in.

use std::fmt;

/// A failure named by its translation key. Ones only a bug can cause have no
/// translation and carry plain English instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalizedError {
    pub key: &'static str,
    pub vars: Vec<(&'static str, String)>,
}

impl From<&'static str> for LocalizedError {
    fn from(key: &'static str) -> Self {
        Self {
            key,
            vars: Vec::new(),
        }
    }
}

impl fmt::Display for LocalizedError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self.key)
    }
}

impl std::error::Error for LocalizedError {}

pub const SUPPORTED_LOCALES: [&str; 5] = ["en", "es", "fr", "de", "pt"];
pub const DEFAULT_LOCALE: &str = "en";

pub fn is_supported_locale(locale: &str) -> bool {
    SUPPORTED_LOCALES.contains(&locale)
}

/// The first supported language in a list of tags such as `pt-BR`, or English.
pub fn locale_from_language_tags<'a>(tags: impl IntoIterator<Item = &'a str>) -> &'static str {
    tags.into_iter()
        .find_map(|tag| {
            let language = tag.split('-').next()?.to_lowercase();
            SUPPORTED_LOCALES.into_iter().find(|held| *held == language)
        })
        .unwrap_or(DEFAULT_LOCALE)
}
