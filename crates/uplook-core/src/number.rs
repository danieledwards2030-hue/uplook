//! Number habits of the original that show in stored data and in what people read.

use serde_json::Value;

/// `Math.round`: a tie goes up, not away from zero.
pub fn round(value: f64) -> f64 {
    let whole = value.floor();
    if value - whole >= 0.5 {
        whole + 1.0
    } else {
        whole
    }
}

/// `Number(text)`: blank is zero, and anything unreadable is NaN.
pub fn parse(text: &str) -> f64 {
    let text = text.trim();
    match text {
        "" => return 0.0,
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        let head = text.get(..2).unwrap_or_default();
        if head.eq_ignore_ascii_case(prefix) {
            return u64::from_str_radix(&text[2..], radix).map_or(f64::NAN, |n| n as f64);
        }
    }
    // Rust also reads "nan" and "inf", which are words here.
    let numeric = |c: char| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-');
    if text.chars().all(numeric) {
        text.parse().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

/// `Number(value)` for what a proto3 JSON field can hold; absent is NaN.
pub fn read(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(text)) => parse(text),
        Some(Value::Null) => 0.0,
        Some(Value::Bool(on)) => f64::from(u8::from(*on)),
        _ => f64::NAN,
    }
}

/// `toFixed`: a value exactly between two goes up, where Rust's formatting would
/// go to the even one. Only a multiple of an eighth can tie at two decimals or fewer.
pub fn fixed(value: f64, decimals: usize) -> String {
    let scale = 10f64.powi(decimals as i32);
    if (value * 8.0).fract() == 0.0 {
        return format!("{:.decimals$}", round(value * scale) / scale);
    }
    format!("{value:.decimals$}")
}

/// Mean of a list, or none of an empty one.
pub(crate) fn mean(values: impl IntoIterator<Item = f64>) -> Option<f64> {
    let (sum, count) = values
        .into_iter()
        .fold((0.0, 0.0), |(sum, count), value| (sum + value, count + 1.0));
    (count > 0.0).then_some(sum / count)
}
