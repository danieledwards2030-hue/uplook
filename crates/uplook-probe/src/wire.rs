//! The `{"$": …}` values PROTOCOL.md uses for what JSON cannot say.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Serialize;
use serde_json::{Value, json};

fn tag(value: &Value) -> Option<&str> {
    value.get("$")?.as_str()
}

pub fn undefined() -> Value {
    json!({ "$": "undefined" })
}

pub fn number(value: f64) -> Value {
    let name = match value {
        v if v.is_nan() => "NaN",
        f64::INFINITY => "Infinity",
        f64::NEG_INFINITY => "-Infinity",
        _ => return json!(value),
    };
    json!({ "$": "num", "v": name })
}

pub fn is_undefined(value: &Value) -> bool {
    tag(value) == Some("undefined")
}

pub fn bytes(data: &[u8]) -> Value {
    json!({ "$": "bytes", "v": STANDARD.encode(data) })
}

pub fn from_bytes(value: &Value) -> Option<Vec<u8>> {
    STANDARD.decode(value.get("v")?.as_str()?).ok()
}

pub fn from_date(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    value
        .get("ms")
        .unwrap_or(value)
        .as_f64()
        .map(|ms| ms as i64)
}

pub fn map<T: Serialize>(rows: Vec<T>, key: impl Fn(&T) -> i64) -> Value {
    let pairs: Vec<Value> = rows.iter().map(|row| json!([key(row), row])).collect();
    json!({ "$": "map", "v": pairs })
}

/// The pairs of a `Map` argument, in order.
pub fn from_map(value: &Value) -> Value {
    value.get("v").cloned().unwrap_or_default()
}

/// Puts back the endless periods that plain JSON holds as null.
pub fn endless(value: Value, field: &str) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, held)| {
                    let held = if key == field && held.is_null() {
                        number(f64::INFINITY)
                    } else {
                        endless(held, field)
                    };
                    (key, held)
                })
                .collect(),
        ),
        Value::Array(items) => {
            Value::Array(items.into_iter().map(|held| endless(held, field)).collect())
        }
        other => other,
    }
}

/// What JSON itself makes of an infinite or unreadable number.
pub fn unreadable_as_null(value: Value) -> Value {
    match value {
        Value::Object(_) if tag(&value) == Some("num") => Value::Null,
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, held)| (key, unreadable_as_null(held)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(unreadable_as_null).collect()),
        other => other,
    }
}

/// Undo the tags inside an argument: undefined keys go, NaN becomes "NaN".
pub fn plain(value: Value) -> Value {
    match value {
        Value::Object(_) if tag(&value) == Some("num") => value["v"].clone(),
        Value::Object(_) if is_undefined(&value) => Value::Null,
        Value::Object(fields) => {
            let kept = fields.into_iter().filter(|(_, v)| !is_undefined(v));
            Value::Object(kept.map(|(k, v)| (k, plain(v))).collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(plain).collect()),
        other => other,
    }
}
