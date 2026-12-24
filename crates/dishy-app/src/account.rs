//! What the signed-in Starlink account says about the user's dish. Loads once when
//! told to and never on a timer, because each load asks the dish through Starlink.

use crate::feed::{RETENTION_MS, Shared, now_ms};
use dishy_cloud::{Account, CloudError, Device, DeviceKind, Read, Session, number};
use dishy_core::telemetry::{TelemetryAccumulator, decode_history_window};
use serde_json::Value;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};

/// Sends requests to a stand-in on this machine, to try the app without an account.
const STAND_IN_PORT: &str = "DISHY_ACCOUNT_PORT";

#[derive(Default)]
pub struct Overview {
    pub loading: bool,
    /// When each dish last reported to Starlink, latest first.
    pub reported_ms: Vec<f64>,
    pub chosen: usize,
    pub uptime_s: Option<f64>,
    pub signal_quality: Option<f64>,
    /// This billing cycle, over every service line on the account.
    pub used_gb: Option<f64>,
    pub loaded_ms: Option<f64>,
    pub error: Option<String>,
    pub signed_out: bool,
}

pub struct AccountFeed {
    /// The chosen dish's readings, in the form the dashboard draws.
    pub live: Shared,
    overview: Arc<Mutex<Overview>>,
    load: Sender<usize>,
}

impl AccountFeed {
    pub fn start(session: Session, wake: impl Fn() + Send + 'static) -> Self {
        let (load, asked) = channel();
        let feed = Self {
            live: Shared::default(),
            overview: Arc::default(),
            load,
        };
        let worker = Worker {
            account: connect(session),
            live: feed.live.clone(),
            overview: feed.overview.clone(),
            held: TelemetryAccumulator::new(RETENTION_MS),
            dishes: Vec::new(),
            showing: None,
        };
        std::thread::spawn(move || worker.run(&asked, &wake));
        feed.load(0);
        feed
    }

    pub fn overview(&self) -> MutexGuard<'_, Overview> {
        lock(&self.overview)
    }

    /// Load a dish by its place in the list. Ignored while one is loading.
    pub fn load(&self, dish: usize) {
        let mut overview = self.overview();
        if !overview.loading {
            overview.loading = self.load.send(dish).is_ok();
        }
    }
}

fn lock(overview: &Mutex<Overview>) -> MutexGuard<'_, Overview> {
    overview
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn connect(session: Session) -> Account {
    match std::env::var(STAND_IN_PORT).map(|port| port.parse()) {
        Ok(Ok(port)) => Account::against_local(session, port),
        _ => Account::new(session),
    }
}

struct Worker {
    account: Account,
    live: Shared,
    overview: Arc<Mutex<Overview>>,
    held: TelemetryAccumulator,
    dishes: Vec<Device>,
    showing: Option<String>,
}

impl Worker {
    /// Ends when the app lets go of the feed.
    fn run(mut self, asked: &Receiver<usize>, wake: &dyn Fn()) {
        while let Ok(dish) = asked.recv() {
            let outcome = self.load(dish, wake);
            let mut overview = lock(&self.overview);
            overview.loading = false;
            overview.signed_out = outcome == Err(CloudError::SignedOut);
            overview.error = outcome.err().map(|error| self.describe(&error));
            drop(overview);
            wake();
        }
    }

    /// A device's refusal can quote its id, which has no place on screen.
    fn describe(&self, error: &CloudError) -> String {
        let text = error.to_string();
        match (error, &self.showing) {
            (CloudError::Device(_), Some(id)) => {
                format!("Your dish did not answer: {}", text.replace(id, "the dish"))
            }
            _ => text,
        }
    }

    fn load(&mut self, asked: usize, wake: &dyn Fn()) -> Result<(), CloudError> {
        // The list can come back in another order, so hold on to the dish itself.
        let wanted = self.dishes.get(asked).map(|dish| dish.id.clone());
        let mut dishes = self.account.devices()?;
        dishes.retain(|device| device.kind == DeviceKind::Dish);
        dishes.sort_by(|a, b| b.reported_ms.total_cmp(&a.reported_ms));
        self.dishes = dishes;
        let chosen = self
            .dishes
            .iter()
            .position(|dish| Some(&dish.id) == wanted.as_ref())
            .unwrap_or(0);
        let Some(dish) = self.dishes.get(chosen).cloned() else {
            return Err(CloudError::Unreadable("your account lists no dish"));
        };
        if self.showing.as_ref() != Some(&dish.id) {
            self.showing = Some(dish.id.clone());
            self.held = TelemetryAccumulator::new(RETENTION_MS);
            *self.live.read() = Default::default();
            lock(&self.overview).loaded_ms = None;
        }
        {
            let of = |column: &str| dish.get(column).and_then(number);
            let mut overview = lock(&self.overview);
            overview.reported_ms = self.dishes.iter().map(|dish| dish.reported_ms).collect();
            overview.chosen = chosen;
            overview.uptime_s = of("Uptime");
            overview.signal_quality = of("SignalQuality");
        }
        wake();

        // The rest still loads when the dish itself does not answer.
        let asked_dish = self.ask_dish(&dish.id, wake);
        let usage = self.account.data_usage();
        if let Ok(lines) = &usage {
            lock(&self.overview).used_gb = used_this_cycle(lines);
        }
        asked_dish?;
        lock(&self.overview).loaded_ms = Some(now_ms());
        usage.map(drop)
    }

    fn ask_dish(&mut self, id: &str, wake: &dyn Fn()) -> Result<(), CloudError> {
        let status = self.account.read(id, Read::DishStatus)?;
        let history = self.account.read(id, Read::DishHistory)?;
        let window = decode_history_window(&history, now_ms());
        self.live.record(&mut self.held, window, status);
        wake();
        // Once per dish: it changes over hours, and it is the largest reply.
        if self.live.read().obstruction.is_none() {
            let map = self.account.read(id, Read::ObstructionMap)?;
            self.live.read().obstruction = Some(Arc::new(map));
        }
        Ok(())
    }
}

/// Cycles arrive oldest first, so each line's last is the one running now.
fn used_this_cycle(lines: &[Value]) -> Option<f64> {
    let newest = lines.iter().filter_map(|line| {
        number(&line["billingCyclesAnnotated"].as_array()?.last()?["totalAmountGB"])
    });
    newest.reduce(|sum, gb| sum + gb)
}
