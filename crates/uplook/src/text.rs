//! The original's own wording, looked up by its keys. English only for now.

use serde_json::Value;
use std::sync::LazyLock;

static ENGLISH: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../assets/locales/en.json"))
        .expect("the bundled wording is valid JSON")
});

pub fn text(key: &str) -> Option<&'static str> {
    key.split('.')
        .try_fold(&*ENGLISH, |held, part| held.get(part))?
        .as_str()
}
