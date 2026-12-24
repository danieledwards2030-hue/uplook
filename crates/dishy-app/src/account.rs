//! What the signed-in Starlink account says about the user's dish. Each load asks the
//! dish through Starlink, so it repeats only while the window is there to be read.

use crate::feed::{RETENTION_MS, Shared, now_ms};
use crate::login::Login;
use dishy_cloud::{Account, CloudError, Device, DeviceKind, Read, ServiceLine, number};
use dishy_core::telemetry::{OutageEvent, TelemetryAccumulator};
use dishy_recorder::{SkySnapshot, Store};
use serde_json::Value;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The cadence the user asked for, and the dish's own over a local network. Each asks
/// only for the history, which holds every second since the last. Do not shorten it.
const LIVE_EVERY: Duration = Duration::from_secs(5);
/// Everything that moves slower than that: the dish's status and last report.
const STATUS_EVERY: Duration = Duration::from_secs(60);
/// Plans and data use move slowest of all.
const PLAN_EVERY: Duration = Duration::from_secs(15 * 60);
const DISH_REMEMBERS_MS: f64 = 14.0 * 60_000.0;

#[derive(Default)]
pub struct Overview {
    /// Someone is waiting on a load they asked for.
    pub loading: bool,
    /// Any load is under way.
    busy: bool,
    /// Timed loads that have failed in a row, which spaces the next ones out.
    failures: u32,
    /// When each dish last reported to Starlink, latest first.
    pub reported_ms: Vec<f64>,
    pub chosen: usize,
    pub dish: Option<String>,
    /// What the recorder kept of its log.
    pub past_events: Arc<Vec<OutageEvent>>,
    /// Hourly copies of its map, oldest first.
    pub skies: Arc<Vec<SkySnapshot>>,
    pub uptime_s: Option<f64>,
    pub signal_quality: Option<f64>,
    /// The plan the chosen dish is on.
    pub plan: Option<Arc<ServiceLine>>,
    pub loaded_ms: Option<f64>,
    pub error: Option<String>,
    pub signed_out: bool,
    /// When the last load ended, however it went.
    finished: Option<Instant>,
}

struct Load {
    dish: usize,
    timed: bool,
}

pub struct AccountFeed {
    /// The chosen dish's readings, in the form the dashboard draws.
    pub live: Shared,
    overview: Arc<Mutex<Overview>>,
    load: Sender<Load>,
}

impl AccountFeed {
    pub fn start(login: Login, wake: impl Fn() + Send + 'static) -> Self {
        let (load, asked) = channel();
        let feed = Self {
            live: Shared::default(),
            overview: Arc::default(),
            load,
        };
        let worker = Worker {
            account: dishy_recorder::account(login.session, login.vault),
            live: feed.live.clone(),
            overview: feed.overview.clone(),
            held: TelemetryAccumulator::new(RETENTION_MS),
            dishes: Vec::new(),
            showing: None,
            status_read: None,
            plan_read: None,
            lines: Vec::new(),
            store: dishy_recorder::folder()
                .ok()
                .and_then(|folder| Store::open(&folder).ok()),
        };
        std::thread::spawn(move || worker.run(&asked, &wake));
        feed.load(0);
        feed
    }

    /// The dish on show, as Starlink names it.
    pub fn dish(&self) -> Option<String> {
        self.overview().dish.clone()
    }

    pub fn overview(&self) -> MutexGuard<'_, Overview> {
        lock(&self.overview)
    }

    /// Load a dish by its place in the list. Ignored while one is loading.
    pub fn load(&self, dish: usize) {
        let mut overview = self.overview();
        if !overview.loading {
            overview.loading = self.load.send(Load { dish, timed: false }).is_ok();
            overview.busy |= overview.loading;
        }
    }

    /// Call while the window can be seen. Loads when it is time, and returns how long
    /// to wait before calling again.
    pub fn keep_live(&self) -> Duration {
        let mut overview = self.overview();
        let Some(finished) = overview.finished.filter(|_| !overview.busy) else {
            return LIVE_EVERY;
        };
        let every = (LIVE_EVERY * 2u32.pow(overview.failures.min(4))).min(STATUS_EVERY);
        if let Some(left) = every
            .checked_sub(finished.elapsed())
            .filter(|d| !d.is_zero())
        {
            return left;
        }
        let dish = overview.chosen;
        overview.busy = self.load.send(Load { dish, timed: true }).is_ok();
        LIVE_EVERY
    }
}

fn lock(overview: &Mutex<Overview>) -> MutexGuard<'_, Overview> {
    overview
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct Worker {
    account: Account,
    live: Shared,
    overview: Arc<Mutex<Overview>>,
    held: TelemetryAccumulator,
    dishes: Vec<Device>,
    showing: Option<String>,
    status_read: Option<Instant>,
    plan_read: Option<Instant>,
    lines: Vec<Arc<ServiceLine>>,
    /// What the background recorder keeps. Only read here.
    store: Option<Store>,
}

fn due(last: Option<Instant>, every: Duration) -> bool {
    last.is_none_or(|last| last.elapsed() >= every)
}

impl Worker {
    /// Ends when the app lets go of the feed.
    fn run(mut self, asked: &Receiver<Load>, wake: &dyn Fn()) {
        while let Ok(asked) = asked.recv() {
            let outcome = self.load(&asked, wake);
            let mut overview = lock(&self.overview);
            overview.busy = false;
            overview.loading &= asked.timed;
            overview.failures = if outcome.is_ok() {
                0
            } else {
                overview.failures + 1
            };
            overview.finished = Some(Instant::now());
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

    fn load(&mut self, asked: &Load, wake: &dyn Fn()) -> Result<(), CloudError> {
        if asked.timed
            && !due(self.status_read, STATUS_EVERY)
            && let Some(id) = self.showing.clone()
        {
            return self.read_history(&id, None);
        }
        // The list can come back in another order, so hold on to the dish itself.
        let wanted = self.dishes.get(asked.dish).map(|dish| dish.id.clone());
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
            self.status_read = None;
            let mut overview = lock(&self.overview);
            overview.loaded_ms = None;
            overview.dish = Some(dish.id.clone());
            overview.past_events = Arc::default();
            overview.skies = Arc::default();
            overview.plan = self.plan_of(&dish.id);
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
        if !asked.timed || due(self.plan_read, PLAN_EVERY) {
            self.lines = self
                .account
                .service_lines()?
                .into_iter()
                .map(Arc::new)
                .collect();
            self.plan_read = Some(Instant::now());
            lock(&self.overview).plan = self.plan_of(&dish.id);
        }
        asked_dish
    }

    fn plan_of(&self, dish: &str) -> Option<Arc<ServiceLine>> {
        let theirs = self.lines.iter().find(|line| line.serves(dish));
        let only = self.lines.first().filter(|_| self.lines.len() == 1);
        theirs.or(only).cloned()
    }

    fn read_history(&mut self, id: &str, status: Option<Value>) -> Result<(), CloudError> {
        let history = self.account.read(id, Read::DishHistory)?;
        // Longer ago than the dish remembers: the recorder may have what is between.
        let newest = self.held.samples().last().map_or(0.0, |s| s.timestamp_ms);
        if now_ms() - newest > DISH_REMEMBERS_MS
            && let Some(store) = &self.store
            && let Ok(kept) = store.samples(id, now_ms() - RETENTION_MS)
            && kept
                .last()
                .is_some_and(|sample| sample.timestamp_ms > newest)
        {
            self.held = TelemetryAccumulator::new(RETENTION_MS);
            self.held.seed(&kept);
        }
        self.live.record(&mut self.held, &history, status);
        lock(&self.overview).loaded_ms = Some(now_ms());
        Ok(())
    }

    fn ask_dish(&mut self, id: &str, wake: &dyn Fn()) -> Result<(), CloudError> {
        let status = self.account.read(id, Read::DishStatus)?;
        self.read_history(id, Some(status))?;
        self.status_read = Some(Instant::now());
        if let Some(store) = &self.store {
            let (events, skies) = (store.events(id), store.skies(id));
            let mut overview = lock(&self.overview);
            overview.past_events = Arc::new(events.unwrap_or_default());
            overview.skies = Arc::new(skies.unwrap_or_default());
        }
        wake();
        // Once per dish: it changes over hours, and it is the largest reply.
        if self.live.read().obstruction.is_none() {
            let map = self.account.read(id, Read::ObstructionMap)?;
            self.live.read().obstruction = Some(Arc::new(map));
        }
        Ok(())
    }
}
