//! The recording thread. It owns every device call and runs whether or not a
//! window is showing; the interface only reads what it leaves in `Shared`.

use serde_json::Value;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;
use uplook_core::telemetry::{
    OutageEvent, RouterReadings, TelemetryAccumulator, TelemetrySample, decode_history_window,
    decode_outage_events,
};
use uplook_device::{DISH_HANDLE_URL, DeviceClient, DeviceError, Schema};

/// The original recorder's own cadence. Do not shorten it.
const POLL_EVERY: Duration = Duration::from_secs(5);
const DEMO_EVERY: Duration = Duration::from_secs(1);
pub const RETENTION_MS: f64 = 6.0 * 3_600_000.0;
/// A few missed polls, so one failure does not swap what is on screen.
const SILENT_AFTER_MS: f64 = 30_000.0;
const TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// Replays the bundled samples. Touches no network.
    Demo,
    /// Polls the dish, and only the dish.
    Dish,
}

#[derive(Default)]
pub struct Live {
    pub samples: Arc<Vec<TelemetrySample>>,
    /// The dish's own log of what went wrong and when.
    pub events: Arc<Vec<OutageEvent>>,
    pub status: Value,
    pub obstruction: Option<Arc<Value>>,
    pub error: Option<String>,
    /// Samples taken since launch, which is how the self-test sees recording go on.
    pub recorded: usize,
}

struct DemoGate {
    active: Mutex<bool>,
    changed: Condvar,
}

impl Default for DemoGate {
    fn default() -> Self {
        Self {
            active: Mutex::new(true),
            changed: Condvar::new(),
        }
    }
}

#[derive(Clone, Default)]
pub struct Shared {
    live: Arc<Mutex<Live>>,
    demo_gate: Arc<DemoGate>,
}

impl Shared {
    pub fn read(&self) -> MutexGuard<'_, Live> {
        self.live
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn set_demo_active(&self, active: bool) {
        let mut cur = self
            .demo_gate
            .active
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if *cur != active {
            *cur = active;
            if active {
                self.demo_gate.changed.notify_all();
            }
        }
    }

    fn wait_until_demo_active(&self) {
        let mut cur = self
            .demo_gate
            .active
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        while !*cur {
            cur = self
                .demo_gate
                .changed
                .wait(cur)
                .unwrap_or_else(|p| p.into_inner());
        }
    }

    /// Reads are failing and the last good one is too old to go on showing as current.
    pub fn is_silent(&self) -> bool {
        let live = self.read();
        let recent = |sample: &TelemetrySample| now_ms() - sample.timestamp_ms < SILENT_AFTER_MS;
        live.error.is_some() && !live.samples.last().is_some_and(recent)
    }

    /// Takes the dish's history, and its status where that was asked for too.
    pub fn record(&self, held: &mut TelemetryAccumulator, history: &Value, status: Option<Value>) {
        let window = decode_history_window(history, now_ms());
        let fresh = held.ingest(window, RouterReadings::default()).len();
        let events = decode_outage_events(history);
        let mut live = self.read();
        live.samples = Arc::new(held.samples().to_vec());
        if let Ok(events) = events {
            live.events = Arc::new(events);
        }
        if let Some(status) = status {
            live.status = status;
        }
        live.recorded += fresh;
        live.error = None;
    }
}

pub fn now_ms() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64
}

pub fn start(source: Source, wake: impl Fn() + Send + 'static) -> Shared {
    let shared = Shared::default();
    let writer = shared.clone();
    std::thread::Builder::new()
        .name("recorder".into())
        .spawn(move || match source {
            Source::Demo => demo(&writer, &wake),
            Source::Dish => dish(&writer, &wake),
        })
        .expect("the recorder thread starts");
    shared
}

fn dish(shared: &Shared, wake: &dyn Fn()) {
    let client = DeviceClient::new(DISH_HANDLE_URL, Schema::bundled(), TIMEOUT);
    let mut held = TelemetryAccumulator::new(RETENTION_MS);
    loop {
        let poll = || -> Result<_, DeviceError> { Ok((client.status()?, client.history()?)) };
        match poll() {
            Ok((status, history)) => {
                shared.record(&mut held, &history, Some(status));
                // Once: the map changes over hours, and it is the largest reply.
                if shared.read().obstruction.is_none()
                    && let Ok(map) = client.obstruction_map()
                {
                    shared.read().obstruction = Some(Arc::new(map));
                }
            }
            Err(error) => shared.read().error = Some(error.to_string()),
        }
        wake();
        std::thread::sleep(POLL_EVERY);
    }
}

fn sample(text: &str, key: &str) -> Value {
    let mut reply: Value = serde_json::from_str(text).expect("bundled samples are valid JSON");
    reply[key].take()
}

fn demo(shared: &Shared, wake: &dyn Fn()) {
    let mut history = sample(
        include_str!("../../../assets/fixtures/sample-history.json"),
        "dishGetHistory",
    );
    let status = sample(
        include_str!("../../../assets/fixtures/sample-status.json"),
        "dishGetStatus",
    );
    let map = sample(
        include_str!("../../../assets/fixtures/sample-obstruction.json"),
        "dishGetObstructionMap",
    );
    shared.read().obstruction = Some(Arc::new(map));
    let mut held = TelemetryAccumulator::new(RETENTION_MS);
    let mut counter: u64 = history["current"]
        .as_str()
        .and_then(|text| text.parse().ok())
        .unwrap_or(900);
    loop {
        shared.wait_until_demo_active();
        // Advancing the counter alone walks the ring, as the dish does.
        counter += 1;
        history["current"] = counter.to_string().into();
        shared.record(&mut held, &history, Some(status.clone()));
        wake();
        std::thread::sleep(DEMO_EVERY);
    }
}
