use crate::account::AccountFeed;
use crate::alerts::Alerts;
use crate::feed::{self, Shared, Source};
use crate::history::History;
use crate::login::{self, Outcome};
use crate::look::{
    AMBER, CANVAS, CRITICAL, GOOD, MUTED, OUTLINE, SURFACE, SURFACE_ALT, TEXT, apply_theme,
    brand_mark, duration, nav_tab, outlined_button, primary_button, status_text, time_since,
};
use crate::network::Network;
use crate::overview::Overview;
use crate::plan::Plan;
use crate::selftest::{Failures, PreviewTour, SelfTest};
use crate::sky::Sky;
use crate::speedtest::SpeedTest;
use crate::{dish, events};
use eframe::egui::{self, Margin, RichText, Stroke};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use uplook_core::telemetry::{OutageEvent, TelemetrySample, canonical_cause};
use uplook_recorder::SkySnapshot;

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
    SpeedTest,
    Plan,
}

pub struct App {
    pub shared: Shared,
    sky: Result<Sky, String>,
    page: Page,
    overview: Overview,
    history: History,
    network: Network,
    speedtest: SpeedTest,
    plan: Plan,
    alerts: Alerts,
    signing_in: Option<Receiver<Outcome>>,
    account: Option<AccountFeed>,
    account_error: Option<String>,
    source: Source,
    fake_mode: bool,
    test: Option<SelfTest>,
    tour: Option<PreviewTour>,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        source: Source,
        test_folder: Option<PathBuf>,
        fake_port: Option<u16>,
        preview_folder: Option<PathBuf>,
        failures: Failures,
    ) -> Result<Self, String> {
        apply_theme(&cc.egui_ctx);
        let ctx = cc.egui_ctx.clone();
        let wake = move || ctx.request_repaint();
        let gl = cc.gl.as_ref().ok_or("OpenGL is not available")?;
        let fake_mode = fake_port.is_some();
        let persist_prefs = test_folder.is_none() && !fake_mode;
        let account = fake_port.map(|port| AccountFeed::start_local(port, wake.clone()));
        let signing_in = if test_folder.is_none() && !fake_mode {
            login::resume(wake.clone())
        } else {
            None
        };
        Ok(Self {
            shared: feed::start(source, wake.clone()),
            sky: Sky::new(gl),
            page: Page::Overview,
            overview: Overview::default(),
            history: History::default(),
            network: Network::default(),
            speedtest: SpeedTest::default(),
            plan: Plan::default(),
            alerts: Alerts::new(persist_prefs),
            signing_in,
            account,
            account_error: None,
            source,
            fake_mode,
            test: test_folder.map(|folder| SelfTest::new(folder, failures)),
            tour: preview_folder.filter(|_| fake_mode).map(PreviewTour::new),
        })
    }

    pub fn fake_ready(&self) -> bool {
        self.account
            .as_ref()
            .is_some_and(|a| a.overview().loaded_ms.is_some() && a.overview().main_router.is_ok())
    }

    pub fn open_alerts_popover(&mut self, open: bool) {
        self.alerts.set_open(open);
    }

    pub fn show_plan_page(&mut self) {
        self.page = Page::Plan;
    }

    pub fn has_plan(&self) -> bool {
        self.account
            .as_ref()
            .is_some_and(|a| a.overview().plan.is_some())
    }

    pub fn show_speedtest_page(&mut self) {
        self.page = Page::SpeedTest;
    }

    pub fn start_fake_speedtest(&mut self) -> bool {
        if !self.fake_mode {
            return false;
        }
        self.account
            .as_ref()
            .is_some_and(|a| self.speedtest.trigger_start(a))
    }

    pub fn speedtest_running_with_samples(&self) -> bool {
        self.speedtest.is_running_with_samples()
    }

    pub fn speedtest_retrying(&self) -> bool {
        self.speedtest.is_retrying()
    }

    pub fn speedtest_done(&self) -> bool {
        self.speedtest.is_done()
    }

    pub fn show_network_page(&mut self) {
        self.page = Page::Network;
    }

    pub fn has_router_status(&self) -> bool {
        self.account
            .as_ref()
            .is_some_and(|a| a.overview().router.status_read_ms.is_some())
    }

    pub fn offline_state_ready(&self) -> bool {
        self.account.as_ref().is_some_and(|a| {
            let ov = a.overview();
            ov.dish_unreachable || ov.internet_unreachable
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

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let error = self.shared.read().error.clone();
        let through_starlink = self.account_shown().is_some();

        let bar = egui::Frame::new()
            .fill(SURFACE_ALT)
            .inner_margin(Margin::symmetric(18, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    brand_mark(ui, 24.0);
                    ui.label(RichText::new("Uplook").size(16.5).strong().color(TEXT));
                    ui.add_space(4.0);

                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        for (page, name) in [
                            (Page::Overview, "Overview"),
                            (Page::History, "History"),
                            (Page::Events, "Events"),
                            (Page::Dish, "Dish"),
                            (Page::Network, "Network"),
                            (Page::SpeedTest, "Speed test"),
                            (Page::Plan, "Plan"),
                        ] {
                            if nav_tab(ui, self.page == page, name).clicked() {
                                self.page = page;
                            }
                        }
                    });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        if self.signing_in.is_some() {
                            ui.spinner();
                        } else if self.account.is_some() {
                            if outlined_button(ui, "Sign out").clicked() {
                                self.account = None;
                                if !self.fake_mode {
                                    login::sign_out();
                                }
                            }
                        } else if primary_button(ui, "Sign in to Starlink").clicked() {
                            self.account_error = None;
                            let ctx = ui.ctx().clone();
                            self.signing_in = Some(login::sign_in(move || ctx.request_repaint()));
                        }

                        self.alerts.bell_button(ui, feed::now_ms());

                        let (acct_dish_off, acct_inet_off) = self
                            .account_shown()
                            .map(|a| {
                                let ov = a.overview();
                                (ov.dish_unreachable, ov.internet_unreachable)
                            })
                            .unwrap_or((false, false));

                        let (color, text) = match self.source {
                            _ if acct_inet_off => (AMBER, "Cannot reach Starlink"),
                            _ if acct_dish_off => (CRITICAL, "Dish offline"),
                            _ if through_starlink => (GOOD, "Connected via Starlink"),
                            Source::Demo => (AMBER, "Sample data"),
                            Source::Dish if error.is_none() => (GOOD, "Local dish"),
                            Source::Dish if self.account.is_some() => {
                                (AMBER, "Dish unreachable locally")
                            }
                            Source::Dish => (CRITICAL, "Dish unreachable"),
                        };
                        let status = status_text(ui, color, text);
                        if let Some(error) = error {
                            status.on_hover_text(error);
                        } else if self.source == Source::Demo && !through_starlink {
                            status.on_hover_text(
                                "Showing bundled sample data. Sign in to see your own dish.",
                            );
                        }
                    });
                });

                if let Some(error) = &self.account_error {
                    ui.add_space(6.0);
                    ui.label(RichText::new(error).color(CRITICAL).size(12.5));
                }
            })
            .response;

        ui.painter().hline(
            bar.rect.x_range(),
            bar.rect.bottom(),
            Stroke::new(1.0, OUTLINE.gamma_multiply(0.45)),
        );
    }
}

impl App {
    fn network_page(&mut self, ui: &mut egui::Ui) {
        let Some(account) = &self.account else {
            empty_signin_state(
                ui,
                "Network & Connected Devices",
                "Sign in to Starlink to inspect your router, connected devices, signal strength, and monthly device traffic.",
            );
            return;
        };
        let router = account.overview().router.clone();
        self.network.show(ui, &router);
    }

    fn speedtest_page(&mut self, ui: &mut egui::Ui) {
        let Some(account) = &self.account else {
            empty_signin_state(
                ui,
                "Speed test",
                "Sign in to Starlink to run an on-demand speed test from your router. \
                 Note: a speed test can use a few hundred MB of data.",
            );
            return;
        };
        self.speedtest.show(ui, account);
    }

    fn plan_page(&mut self, ui: &mut egui::Ui) {
        let Some(account) = &self.account else {
            empty_signin_state(
                ui,
                "Service Plan & Data Usage",
                "Sign in to Starlink to view your active plan, billing cycles, and daily data usage.",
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

pub fn empty_signin_state(ui: &mut egui::Ui, title: &str, body: &str) {
    egui::Frame::new()
        .fill(SURFACE)
        .corner_radius(egui::CornerRadius::same(16))
        .inner_margin(Margin::same(24))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).size(16.0).strong().color(TEXT));
            ui.add_space(4.0);
            ui.label(RichText::new(body).color(MUTED).size(13.5));
        });
}

/// What the account adds to the dashboard, and when it was read.
fn account_bar(ui: &mut egui::Ui, account: &AccountFeed) {
    let overview = account.overview();
    let mut load = None;
    egui::Frame::new()
        .fill(SURFACE)
        .corner_radius(egui::CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                let chosen = overview.chosen;
                let name = |at: usize| {
                    let reported = overview.reported_ms[at];
                    let when = if reported > 0.0 {
                        format!("reported {}", time_since(reported))
                    } else {
                        "has not reported".into()
                    };
                    let label = overview
                        .dish_names
                        .get(at)
                        .and_then(|n| n.as_deref())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("Dish {}", at + 1));
                    format!("{label}, {when}")
                };
                match overview.reported_ms.len() {
                    0 => {}
                    1 => {
                        ui.label(RichText::new(name(0)).strong().color(TEXT));
                    }
                    count => {
                        ui.add_enabled_ui(!overview.loading, |ui| {
                            egui::ComboBox::from_id_salt("dish")
                                .width(250.0)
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
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            ui.label(RichText::new(label).color(MUTED).size(12.5));
                            ui.label(RichText::new(value).color(TEXT).size(12.5));
                        });
                    }
                };
                fact("Uptime", overview.uptime_s.map(duration));
                fact(
                    "Signal quality",
                    overview.signal_quality.map(|q| format!("{q:.2}")),
                );
                let live = overview
                    .loaded_ms
                    .is_some_and(|at| feed::now_ms() - at < LIVE_WITHIN_MS);
                if live {
                    status_text(ui, GOOD, "Live").on_hover_text(
                        "Read from your dish every five seconds while this window shows",
                    );
                } else if let Some(at) = overview.loaded_ms {
                    status_text(ui, AMBER, &format!("Read {}", time_since(at)));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if overview.loading {
                        ui.label(
                            RichText::new("Loading from Starlink")
                                .color(MUTED)
                                .size(12.0),
                        );
                        ui.spinner();
                    } else if outlined_button(ui, "Refresh").clicked() {
                        load = Some(chosen);
                    }
                });
            });
            if let Some(error) = &overview.error {
                ui.add_space(4.0);
                ui.label(RichText::new(error).color(CRITICAL).size(12.5));
            }
        });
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
            if !self.fake_mode {
                login::sign_out();
            }
            self.account_error = Some("Starlink did not accept the login. Sign in again.".into());
        }
        self.speedtest.tick(ctx, self.account.as_ref());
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
        if let Some(mut tour) = self.tour.take() {
            tour.advance(self, ctx);
            self.tour = Some(tour);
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
        let (
            router_id,
            router_status,
            router_status_read_ms,
            feed_key,
            acct_dish_off,
            acct_inet_off,
        ) = if let Some(account) = self.account_shown() {
            let overview = account.overview();
            shown.skies = overview.skies.clone();
            shown.events = with_past(&overview.past_events, &shown.events);
            let rs = overview.router.status.clone();
            let rid = overview.main_router.as_ref().ok().cloned();
            let rs_ms = overview.router.status_read_ms;
            let key = format!("account:{}", overview.dish.as_deref().unwrap_or("none"));
            (
                rid,
                rs.is_object().then_some(rs),
                rs_ms,
                key,
                overview.dish_unreachable,
                overview.internet_unreachable,
            )
        } else {
            let key = match self.source {
                Source::Demo => "demo".to_owned(),
                Source::Dish => "local-dish".to_owned(),
            };
            (None, None, None, key, false, false)
        };
        let local_dish_unreachable = self.source == Source::Dish
            && self.account_shown().is_none()
            && self.shared.read().error.is_some();
        let dish_unreachable = local_dish_unreachable || acct_dish_off;
        let now = feed::now_ms();
        self.alerts.observe(
            &feed_key,
            &shown.status,
            router_id.as_deref(),
            router_status.as_ref(),
            router_status_read_ms,
            &shown.events,
            dish_unreachable,
            acct_inet_off,
            now,
        );

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(CANVAS).inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                self.top_bar(ui);
                egui::Frame::new()
                    .inner_margin(Margin::symmetric(16, 14))
                    .show(ui, |ui| {
                        if let Some(account) = &self.account {
                            account_bar(ui, account);
                            ui.add_space(10.0);
                        }
                        match self.page {
                            Page::Overview => self.overview.show(ui, &shown, &mut self.sky),
                            Page::History => {
                                let dish = self.account.as_ref().and_then(AccountFeed::dish);
                                self.history.show(ui, dish.as_deref());
                            }
                            Page::Events => events::show(ui, &shown),
                            Page::Dish => dish::show(ui, &shown),
                            Page::Network => self.network_page(ui),
                            Page::SpeedTest => self.speedtest_page(ui),
                            Page::Plan => self.plan_page(ui),
                        }
                    });
            });
        self.alerts.show_popover(ui.ctx(), now);
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        if let (Some(gl), Ok(sky)) = (gl, &self.sky) {
            sky.destroy(gl);
        }
    }
}
