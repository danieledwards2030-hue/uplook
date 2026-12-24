//! Which routers the dish says are behind it, from its own status reply.

use crate::number;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const LAST_SEEN_MS: f64 = 60_000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RouterPresence {
    Present,
    /// The Starlink router is there, but only passing traffic to another one.
    Bypassed,
    Absent,
}

impl RouterPresence {
    /// Whether a router that does not answer is nothing to report.
    pub fn silence_expected(self) -> bool {
        self != Self::Present
    }
}

pub fn is_bypassed_role(role: &str) -> bool {
    role.eq_ignore_ascii_case("BYPASSED")
}

/// Routers seen in the last minute, in the dish's order. Older firmware lists only ids.
pub fn fresh_downstream_router_ids(dish: &Value, now_ms: f64) -> Vec<String> {
    let Some(downstream) = dish["downstreamRouters"].as_object() else {
        return dish["connectedRouters"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
    };
    downstream
        .iter()
        .filter(|(_, entry)| {
            let seen_ns = number::read(entry.get("lastSeen"));
            // One with no readable time is taken at the dish's word.
            !seen_ns.is_finite() || seen_ns <= 0.0 || now_ms - seen_ns / 1e6 < LAST_SEEN_MS
        })
        .map(|(id, _)| id.clone())
        .collect()
}

pub fn router_presence(dish: &Value, now_ms: f64) -> RouterPresence {
    let fresh = fresh_downstream_router_ids(dish, now_ms);
    if fresh.is_empty() {
        return RouterPresence::Absent;
    }
    let bypassed = |id: &String| {
        let role = dish["downstreamRouters"][id.as_str()]["role"].as_str();
        role.is_some_and(is_bypassed_role)
    };
    if fresh.iter().any(bypassed) {
        RouterPresence::Bypassed
    } else {
        RouterPresence::Present
    }
}
