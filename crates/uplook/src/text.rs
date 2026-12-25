//! The original's own wording, looked up by its keys. English only for now.
//! Replaces "Dishylink" with "Uplook" at load time without editing the bundled file.

use serde_json::Value;
use std::sync::LazyLock;

fn replace_brand(value: &mut Value) {
    match value {
        Value::String(s) => {
            if s.contains("Dishylink") {
                *s = s.replace("Dishylink", "Uplook");
            }
        }
        Value::Array(items) => {
            for item in items {
                replace_brand(item);
            }
        }
        Value::Object(map) => {
            for val in map.values_mut() {
                replace_brand(val);
            }
        }
        _ => {}
    }
}

static ENGLISH: LazyLock<Value> = LazyLock::new(|| {
    let mut value: Value = serde_json::from_str(include_str!("../../../assets/locales/en.json"))
        .expect("the bundled wording is valid JSON");
    replace_brand(&mut value);
    value
});

pub fn text(key: &str) -> Option<&'static str> {
    key.split('.')
        .try_fold(&*ENGLISH, |held, part| held.get(part))?
        .as_str()
}
