use crate::account::AccountFeed;
use crate::feed::{self, Shared, Source};
use crate::history::History;
use crate::login::{self, Outcome};
use crate::look::{AMBER, CRITICAL, GOOD, MUTED, RAISED, SURFACE, dot, duration, time_since};
use crate::network::Network;
use crate::overview::Overview;
use crate::plan::Plan;
use crate::selftest::{Failures, SelfTest};
use crate::sky::Sky;
use crate::{dish, events};
use dishy_core::telemetry::{OutageEvent, TelemetrySample, canonical_cause};
use dishy_recorder::SkySnapshot;
use eframe::egui::{self, Color32, RichText};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

/// Readings newer than this are as good as live.
const LIVE_WITHIN_MS: f64 = 20_000.0;

/// What a page draws from: one moment's readings, from whichever feed is on show.
pub struct Shown {
    pub samples: Arc<Vec<TelemetrySample>>,
    pub events: Arc<Vec<OutageEvent>>,
    pub status: Value,
    pub map: Option<Arc<Value>>,
    /// Hourly copies of the map, oldest first.
    pub skies: Arc<Vec<SkySnapshot>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Overview,
    History,
    Events,
    Dish,
    Network,
    Plan,
}

pub struct App {
    pub shared: Shared,
    sky: Result<Sky, String>,
    page: Page,
    overview: Overview,
    history: History,
    network: Network,
    plan: Plan,
    signing_in: Option<Receiver<Outcome>>,
    account: Option<AccountFeed>,
    account_error: Option<String>,
    source: Source,
    test: Option<SelfTest>,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        source: Source,
        test_folder: Option<PathBuf>,
        failures: Failures,
    ) -> Result<Self, String> {
        cc.egui_ctx.set_theme(egui::Theme::Dark);
        cc.egui_ctx.global_style_mut(|style| {
            style.visuals.panel_fill = Color32::BLACK;
            style.visuals.extreme_bg_color = SURFACE;
            style.visuals.widgets.noninteractive.bg_stroke.color = RAISED;
        });
        let ctx = cc.egui_ctx.clone();
        let wake = move || ctx.request_repaint();
        let gl = cc.gl.as_ref().ok_or("OpenGL is not available")?;
        Ok(Self {
            shared: feed::start(source, wake.clone()),
            sky: Sky::new(gl),
            page: Page::Overview,
            overview: Overview::default(),
            history: History::default(),
            network: Network::default(),
            plan: Plan::default(),
            // Neither the samples nor the self-test should wait on a login.
            signing_in: if test_folder.is_none() {
                login::resume(wake.clone())
            } else {
                None
            },
            account: None,
            account_error: None,
            source,
            test: test_folder.map(|folder| SelfTest::new(folder, failures)),
        })
    }

    pub fn sky_ready(&self) -> bool {
        self.sky.as_ref().is_ok_and(Sky::has_points)
    }

    /// The account's readings stand in for the samples, and for a dish that cannot be
    /// reached from here. Otherwise the dish's own are better.
    fn account_shown(&self) -> Option<&AccountFeed> {
        self.account
            .as_ref()
            .filter(|_| self.source == Source::Demo || self.shared.is_silent())
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        let error = self.shared.read().error.clone();
        let through_starlink = self.account_shown().is_some();
        ui.horizontal(|ui| {
            ui.heading("Dishylink");
            let (color, text) = match self.source {
                _ if through_starlink => (GOOD, "Your dish, through Starlink"),
                Source::Demo => (AMBER, "Sample data. Sign in to see your own dish"),
                Source::Dish if error.is_none() => (GOOD, "Recording"),
                Source::Dish if self.account.is_some() => {
                    (AMBER, "Your dish stopped answering on this network")
                }
                Source::Dish => (
                    CRITICAL,
                    "Your dish can't be reached on this network. Sign in to see it anyway",
                ),
            };
            dot(ui, color);
            let label = ui.label(RichText::new(text).color(color));
            if let Some(error) = error {
                label.on_hover_text(error);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.signing_in.is_some() {
                    ui.spinner();
                } else if self.account.is_some() {
                    if ui.button("Sign out").clicked() {
                        self.account = None;
                        login::sign_out();
                    }
                } else if ui.button("Sign in to Starlink").clicked() {
                    self.account_error = None;
                    let ctx = ui.ctx().clone();
                    self.signing_in = Some(login::sign_in(move || ctx.request_repaint()));
                }
            });
        });
        if let Some(error) = &self.account_error {
            ui.label(RichText::new(error).color(CRITICAL));
        }
    }
}

impl App {
    fn network_page(&mut self, ui: &mut egui::Ui) {
        let Some(account) = &self.account else {
            let text = "Sign in to Starlink to see your router and the devices on it.";
            ui.label(RichText::new(text).color(MUTED));
            return;
        };
        let router = account.overview().router.clone();
        self.network.show(ui, &router);
    }

    fn plan_page(&mut self, ui: &mut egui::Ui) {
        let Some(account) = &self.account else {
            ui.label(
                RichText::new("Sign in to Starlink to see your plan and data use.").color(MUTED),
            );
            return;
        };
        let (plan, loading) = {
            let overview = account.overview();
            (overview.plan.clone(), overview.loading)
        };
        match plan {
            Some(line) => self.plan.show(ui, &line),
            None if loading => {
                ui.spinner();
            }
            None => {
                ui.label(RichText::new("Starlink named no plan for this dish.").color(MUTED));
            }
        }
    }
}

/// What the account adds to the dashboard, and when it was read.
fn account_bar(ui: &mut egui::Ui, account: &AccountFeed) {
    let overview = account.overview();
    let mut load = None;
    ui.horizontal_wrapped(|ui| {
        let chosen = overview.chosen;
        let name = |at: usize| {
            let reported = overview.reported_ms[at];
            let when = if reported > 0.0 {
                format!("reported {}", time_since(reported))
            } else {
                "has not reported".into()
            };
            format!("Dish {}, {when}", at + 1)
        };
        match overview.reported_ms.len() {
            0 => {}
            1 => {
                ui.label(name(0));
            }
            count => {
                ui.add_enabled_ui(!overview.loading, |ui| {
                    egui::ComboBox::from_id_salt("dish")
                        .width(210.0)
                        .selected_text(name(chosen))
                        .show_ui(ui, |ui| {
                            for at in 0..count {
                                if ui.selectable_label(at == chosen, name(at)).clicked() {
                                    load = Some(at);
                                }
                            }
                        });
                });
            }
        }
        let mut fact = |label: &str, value: Option<String>| {
            if let Some(value) = value {
                ui.label(RichText::new(label).color(MUTED));
                ui.label(value);
            }
        };
        fact("Up", overview.uptime_s.map(duration));
        fact(
            "Signal quality",
            overview.signal_quality.map(|q| format!("{q:.2}")),
        );
        let live = overview
            .loaded_ms
            .is_some_and(|at| feed::now_ms() - at < LIVE_WITHIN_MS);
        if live {
            dot(ui, GOOD);
            ui.label(RichText::new("Live").color(GOOD))
                .on_hover_text("Read from your dish every five seconds while this window shows");
        } else if let Some(at) = overview.loaded_ms {
            ui.label(RichText::new(format!("Read {}", time_since(at))).color(AMBER));
        }
        if overview.loading {
            ui.spinner();
            ui.label(RichText::new("Loading from Starlink").color(MUTED));
        } else if ui.button("Refresh").clicked() {
            load = Some(chosen);
        }
    });
    if let Some(error) = &overview.error {
        ui.label(RichText::new(error).color(CRITICAL));
    }
    drop(overview);
    if let Some(dish) = load {
        account.load(dish);
    }
    // Keeps the ages above true while nothing else is drawing.
    ui.ctx().request_repaint_after_secs(20.0);
}

/// The recorder's events, with the dish's own fresher word on any it still lists.
fn with_past(past: &[OutageEvent], live: &Arc<Vec<OutageEvent>>) -> Arc<Vec<OutageEvent>> {
    let listed = |event: &OutageEvent| {
        live.iter().any(|now| {
            now.start_ms as i64 == event.start_ms as i64
                && canonical_cause(&now.cause) == canonical_cause(&event.cause)
        })
    };
    let mut gone = past.iter().filter(|event| !listed(event)).peekable();
    if gone.peek().is_none() {
        return live.clone();
    }
    Arc::new(gone.chain(live.iter()).cloned().collect())
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if let Some(outcome) = self.signing_in.as_ref().and_then(|o| o.try_recv().ok()) {
            self.signing_in = None;
            match outcome {
                Ok(Some(mut login)) => {
                    self.account_error = login.problem.take();
                    let ctx = ctx.clone();
                    self.account = Some(AccountFeed::start(login, move || ctx.request_repaint()));
                }
                // The window was closed.
                Ok(None) => {}
                Err(error) => self.account_error = Some(error),
            }
        }
        if self
            .account
            .as_ref()
            .is_some_and(|account| account.overview().signed_out)
        {
            self.account = None;
            login::sign_out();
            self.account_error = Some("Starlink did not accept the login. Sign in again.".into());
        }
        let minimized = ctx.input(|input| input.viewport().minimized == Some(true));
        // The router is only ever read through the account, and only to be looked at.
        let network = self.page == Page::Network;
        let account = self
            .account_shown()
            .or(self.account.as_ref().filter(|_| network));
        if !minimized && let Some(account) = account {
            ctx.request_repaint_after(account.keep_live(network));
        }
        if let Some(mut test) = self.test.take() {
            test.advance(self, ctx);
            self.test = Some(test);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let shared = self
            .account_shown()
            .map_or(&self.shared, |account| &account.live)
            .clone();
        let mut shown = {
            let live = shared.read();
            Shown {
                samples: live.samples.clone(),
                events: live.events.clone(),
                status: live.status.clone(),
                map: live.obstruction.clone(),
                skies: Arc::default(),
            }
        };
        if let Some(account) = self.account_shown() {
            let overview = account.overview();
            shown.skies = overview.skies.clone();
            shown.events = with_past(&overview.past_events, &shown.events);
        }
        egui::CentralPanel::default().show(ui, |ui| {
            self.header(ui);
            if let Some(account) = &self.account {
                account_bar(ui, account);
            }
            ui.horizontal(|ui| {
                for (page, name) in [
                    (Page::Overview, "Overview"),
                    (Page::History, "History"),
                    (Page::Events, "Events"),
                    (Page::Dish, "Dish"),
                    (Page::Network, "Network"),
                    (Page::Plan, "Plan"),
                ] {
                    ui.selectable_value(&mut self.page, page, name);
                }
            });
            ui.add_space(8.0);
            match self.page {
                Page::Overview => self.overview.show(ui, &shown, &mut self.sky),
                Page::History => {
                    let dish = self.account.as_ref().and_then(AccountFeed::dish);
                    self.history.show(ui, dish.as_deref());
                }
                Page::Events => events::show(ui, &shown),
                Page::Dish => dish::show(ui, &shown),
                Page::Network => self.network_page(ui),
                Page::Plan => self.plan_page(ui),
            }
        });
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        if let (Some(gl), Ok(sky)) = (gl, &self.sky) {
            sky.destroy(gl);
        }
    }
}
