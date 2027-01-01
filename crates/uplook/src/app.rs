use crate::account::{AccountFeed, MapRead, Router};
use crate::activity::Activity;
use crate::alerts::Alerts;
use crate::dish;
use crate::dish_settings_ui::DishSettingsPage;
use crate::feed::{self, Shared, Source};
use crate::login::{self, Outcome};
use crate::look::{
    ThemeMode, amber, brand_mark, canvas, configure_themes, critical, dish_icon, good,
    load_theme_mode, muted, nav_tab, outline, outlined_button, primary_button, sample_data_note,
    status_text, surface, surface_alt, sync_theme, text, time_since,
};
use crate::network::{Network, NetworkContext};
use crate::overview::{HomeAction, HomeContext, Overview};
use crate::plan::Plan;
use crate::router_settings_ui::RouterSettingsPage;
use crate::selftest::{Failures, SelfTest};
use crate::settings::{Settings, SettingsAction};
use crate::sky::Sky;
use crate::speedtest::SpeedTest;
use eframe::egui::{self, Margin, RichText, Stroke};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use uplook_cloud::ServiceLine;
use uplook_core::telemetry::{OutageEvent, TelemetrySample, canonical_cause};
use uplook_recorder::SkySnapshot;

/// What a page draws from: one moment's readings, from whichever feed is on show.
#[derive(Clone, Default)]
pub struct Shown {
    pub samples: Arc<Vec<TelemetrySample>>,
    pub events: Arc<Vec<OutageEvent>>,
    pub status: Value,
    pub map: Option<Arc<Value>>,
    /// Hourly copies of the map, oldest first.
    pub skies: Arc<Vec<SkySnapshot>>,
}

/// Last real account state held across an expired login so we never fall back to sample data.
#[derive(Clone)]
struct ExpiredSnapshot {
    shown: Shown,
    loaded_ms: Option<f64>,
    dish_label: Option<String>,
    plan: Option<Arc<ServiceLine>>,
    router: Arc<Router>,
    main_router: Result<String, String>,
    router_bypass: bool,
}

fn format_dish_label(name: Option<&str>, index: usize) -> String {
    match name {
        Some(n) => format!("Dish: {n}"),
        None => format!("Dish {}", index + 1),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Home,
    Activity,
    Network,
    Settings,
}

impl Page {
    fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Activity => "Activity",
            Self::Network => "Network",
            Self::Settings => "Settings",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Subview {
    Dish,
    DishSettings,
    RouterSettings,
    Plan,
    SpeedTest,
    Satellites,
    SetupHelper,
    CompareDishes,
}

pub struct App {
    pub shared: Shared,
    sky: Result<Sky, String>,
    page: Page,
    subview: Option<(Subview, Page)>,
    overview: Overview,
    activity: Activity,
    network: Network,
    speedtest: SpeedTest,
    plan: Plan,
    settings: Settings,
    dish_settings: DishSettingsPage,
    router_settings: RouterSettingsPage,
    alerts: Alerts,
    signing_in: Option<Receiver<Outcome>>,
    #[cfg(target_os = "macos")]
    mac_signin: Option<crate::macos_signin::SignInWindow>,
    account: Option<AccountFeed>,
    account_error: Option<String>,
    login_expired: bool,
    expired: Option<ExpiredSnapshot>,
    source: Source,
    fake_mode: bool,
    test: Option<SelfTest>,
    import_screen: crate::import_ui::ImportScreen,
    needs_setup: bool,
    persist_prefs: bool,
    demo: Option<crate::demo::DemoData>,
    dish_location: crate::location::LocationPanel,
    satellites: crate::satellites::SatellitesView,
    setup_helper: crate::setup_helper::SetupHelper,
    move_card: crate::insights::MoveCard,
    firmware_card: crate::insights::FirmwareCard,
    energy_panel: dish::EnergyBatteryPanel,
    compare: crate::insights::Compare,
    theme_mode: ThemeMode,
    restore_rx: Option<Receiver<Result<String, String>>>,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        source: Source,
        test_folder: Option<PathBuf>,
        fake_port: Option<u16>,
        failures: Failures,
    ) -> Result<Self, String> {
        let theme_mode = uplook_recorder::folder()
            .ok()
            .map(|f| load_theme_mode(&f))
            .unwrap_or_default();
        configure_themes(&cc.egui_ctx);
        sync_theme(&cc.egui_ctx, theme_mode);
        let ctx = cc.egui_ctx.clone();
        let wake = move || ctx.request_repaint();
        let gl = cc.gl.as_ref().ok_or("OpenGL is not available")?;
        let fake_mode = fake_port.is_some();
        let persist_prefs = test_folder.is_none() && !fake_mode;
        let needs_setup = if cfg!(all(target_os = "macos", feature = "app-store")) {
            uplook_recorder::folder()
                .ok()
                .is_some_and(|f| !uplook_recorder::migrate::is_setup_complete(&f))
        } else {
            false
        };
        let account = fake_port.map(|port| AccountFeed::start_local(port, wake.clone()));
        let signing_in = if test_folder.is_none() && !fake_mode && !needs_setup {
            login::resume(wake.clone())
        } else {
            None
        };
        let mut network = Network::default();
        let mut dish_location = crate::location::LocationPanel::default();
        if !persist_prefs {
            network.use_temp_prefs_folder(None);
            dish_location.use_temp_folder(None);
        }
        Ok(Self {
            shared: feed::start(source, wake.clone()),
            sky: Sky::new(gl),
            page: Page::Home,
            subview: None,
            overview: Overview::default(),
            activity: Activity::default(),
            network,
            speedtest: SpeedTest::default(),
            plan: Plan::default(),
            settings: Settings::new(),
            dish_settings: DishSettingsPage::default(),
            router_settings: RouterSettingsPage::default(),
            alerts: Alerts::new(persist_prefs),
            signing_in,
            #[cfg(target_os = "macos")]
            mac_signin: None,
            account,
            account_error: None,
            login_expired: false,
            expired: None,
            source,
            fake_mode,
            test: test_folder.map(|folder| SelfTest::new(folder, failures)),
            import_screen: crate::import_ui::ImportScreen::default(),
            needs_setup,
            persist_prefs,
            demo: None,
            dish_location,
            satellites: crate::satellites::SatellitesView::default(),
            setup_helper: crate::setup_helper::SetupHelper::default(),
            move_card: crate::insights::MoveCard::default(),
            firmware_card: crate::insights::FirmwareCard::default(),
            energy_panel: dish::EnergyBatteryPanel::default(),
            compare: crate::insights::Compare::default(),
            theme_mode,
            restore_rx: None,
        })
    }

    fn enter_demo(&mut self) {
        let now = feed::now_ms();
        let data = crate::demo::DemoData::build(now);
        self.network
            .use_temp_prefs_folder(Some(data.folder.clone()));
        self.dish_location
            .use_temp_folder(Some(data.folder.clone()));
        self.dish_settings.seed_demo(
            &data.dish_id,
            &data.dish_name,
            data.dish_config.clone(),
            now,
        );
        self.router_settings.seed_demo(
            &data.dish_id,
            &data.dish_name,
            &data.router_id,
            data.router_config.clone(),
        );
        self.alerts = Alerts::new(false);
        self.alerts.seed_demo(now);
        self.demo = Some(data);
        self.page = Page::Home;
        self.subview = None;
    }

    fn exit_demo(&mut self) {
        self.demo = None;
        self.alerts = Alerts::new(self.persist_prefs);
        self.settings = Settings::new();
        self.dish_settings = DishSettingsPage::default();
        self.router_settings = RouterSettingsPage::default();
        self.network = Network::default();
        self.dish_location = crate::location::LocationPanel::default();
        if !self.persist_prefs {
            self.network.use_temp_prefs_folder(None);
            self.dish_location.use_temp_folder(None);
        }
        if cfg!(all(target_os = "macos", feature = "app-store")) {
            self.needs_setup = uplook_recorder::folder()
                .ok()
                .is_some_and(|f| !uplook_recorder::migrate::is_setup_complete(&f));
        }
        self.page = Page::Home;
        self.subview = None;
    }

    pub fn sky_ready(&self) -> bool {
        self.sky.as_ref().is_ok_and(Sky::has_points)
    }

    fn show_page(&mut self, page: Page) {
        self.page = page;
        self.subview = None;
    }

    pub fn open_subview(&mut self, view: Subview, return_to: Page) {
        if self.demo.is_none() {
            if view == Subview::DishSettings {
                let dish_id = self.account.as_ref().and_then(AccountFeed::dish);
                let dish_name = self.active_dish_name();
                self.dish_settings.on_open(dish_id.as_deref(), &dish_name);
            } else if view == Subview::RouterSettings {
                let dish_id = self.account.as_ref().and_then(AccountFeed::dish);
                let dish_name = self.active_dish_name();
                self.router_settings.on_open(dish_id.as_deref(), &dish_name);
            }
        }
        self.subview = Some((view, return_to));
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() || self.needs_setup {
            return;
        }
        use egui::{Key, Modifiers};
        let (go_1, go_2, go_3, go_4, go_5, close_sub, next_dish, jump_filter, slash) = ctx
            .input_mut(|i| {
                let cmd = Modifiers::COMMAND;
                (
                    i.consume_key(cmd, Key::Num1),
                    i.consume_key(cmd, Key::Num2),
                    i.consume_key(cmd, Key::Num3),
                    i.consume_key(cmd, Key::Num4),
                    i.consume_key(cmd, Key::Num5),
                    i.consume_key(cmd, Key::OpenBracket),
                    i.consume_key(cmd, Key::CloseBracket),
                    i.consume_key(cmd, Key::K),
                    i.consume_key(Modifiers::NONE, Key::Slash),
                )
            });

        if go_1 {
            self.show_page(Page::Home);
        } else if go_2 {
            self.show_page(Page::Activity);
        } else if go_3 {
            self.show_page(Page::Network);
        } else if go_4 {
            self.show_page(Page::Settings);
        } else if go_5 && (self.account.is_some() || self.demo.is_some()) {
            self.open_subview(Subview::Dish, self.page);
        } else if close_sub {
            if let Some((_, ret)) = self.subview.take() {
                self.page = ret;
            } else if self.page == Page::Network {
                self.network.close_inner_view();
            }
        } else if next_dish && let Some(account) = &self.account {
            let next_id = {
                let ov = account.overview();
                if ov.dish_ids.len() >= 2 {
                    let next = (ov.chosen + 1) % ov.dish_ids.len();
                    ov.dish_ids.get(next).cloned()
                } else {
                    None
                }
            };
            if next_id.is_some() {
                account.load(next_id);
            }
        } else if jump_filter {
            self.show_page(Page::Network);
            self.network.focus_filter();
        } else if slash
            && self.subview.is_none()
            && self.page == Page::Network
            && self.network.is_on_device_list()
        {
            self.network.focus_filter();
        }
    }

    fn account_shown(&self) -> Option<&AccountFeed> {
        self.account
            .as_ref()
            .filter(|_| self.source == Source::Demo || self.shared.is_silent())
    }

    fn begin_sign_in(&mut self, ctx: &egui::Context) {
        self.account_error = None;
        // Keep any expired-login snapshot and message visible until sign-in actually succeeds.
        #[cfg(target_os = "macos")]
        {
            let _ = ctx;
            if let Some(prev) = self.mac_signin.take() {
                prev.close();
            }
            match crate::macos_signin::SignInWindow::open() {
                Ok(win) => self.mac_signin = Some(win),
                Err(error) => self.account_error = Some(error),
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let ctx = ctx.clone();
            self.signing_in = Some(login::sign_in(move || ctx.request_repaint()));
        }
    }

    fn is_signing_in(&self) -> bool {
        #[cfg(target_os = "macos")]
        if self.mac_signin.is_some() {
            return true;
        }
        self.signing_in.is_some()
    }

    fn sign_out(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(win) = self.mac_signin.take() {
            win.close();
        }
        self.signing_in = None;
        self.account = None;
        self.login_expired = false;
        self.expired = None;
        self.subview = None;
        self.router_settings = RouterSettingsPage::default();
        self.dish_settings = DishSettingsPage::default();
        self.speedtest = SpeedTest::default();
        self.plan = Plan::default();
        if !self.fake_mode {
            login::sign_out();
        }
    }

    fn dish_index(ov: &crate::account::Overview) -> usize {
        ov.dish
            .as_deref()
            .and_then(|id| ov.dish_ids.iter().position(|d| d == id))
            .unwrap_or(ov.chosen)
    }

    fn current_dish_name(account: &AccountFeed) -> String {
        let ov = account.overview();
        let idx = Self::dish_index(&ov);
        ov.dish_names
            .get(idx)
            .and_then(|n| n.as_deref())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Dish {}", idx + 1))
    }

    fn active_dish_name(&self) -> String {
        if let Some(demo) = &self.demo {
            return demo.dish_name.clone();
        }
        self.account
            .as_ref()
            .map(Self::current_dish_name)
            .unwrap_or_else(|| "Dish".into())
    }

    fn dish_configs_folder(&self) -> Option<PathBuf> {
        if self.fake_mode || self.demo.is_some() {
            None
        } else {
            uplook_recorder::folder().ok()
        }
    }

    fn active_dish_sleep_status(
        &self,
    ) -> Option<(uplook_recorder::dish_settings::SleepStatus, bool)> {
        let folder = self.dish_configs_folder()?;
        let dish_id = self.account.as_ref().and_then(AccountFeed::dish)?;
        uplook_recorder::dish_settings::saved_sleep_status(&folder, &dish_id, feed::now_ms())
    }

    fn status_summary(&self) -> (egui::Color32, String, String) {
        if self.demo.is_some() {
            return (
                amber(),
                "Demo mode".into(),
                "Showing offline demo data. Nothing on the network is contacted.".into(),
            );
        }
        let error = self.shared.read().error.clone();
        let through_starlink = self.account_shown().is_some();
        if self.login_expired {
            return (
                amber(),
                "Login expired".into(),
                "Your Starlink login expired and background recording has stopped.".into(),
            );
        }
        if let Some(account) = self.account_shown() {
            let (inet_off, quiet, dish_off, acct_err, dish_id) = {
                let ov = account.overview();
                (
                    ov.internet_unreachable,
                    ov.dish_quiet,
                    ov.dish_unreachable,
                    ov.error.is_some(),
                    ov.dish.clone(),
                )
            };
            if inet_off {
                return (
                    amber(),
                    "Can't reach Starlink".into(),
                    "This computer cannot reach Starlink — check your internet connection.".into(),
                );
            }
            if (quiet || dish_off || acct_err)
                && let Some(folder) = self.dish_configs_folder()
                && let Some(id) = dish_id.as_deref()
            {
                if let Some(reboot) =
                    uplook_recorder::dish_settings::reboot_in_grace(&folder, id, feed::now_ms())
                {
                    return (
                        muted(),
                        "Restarting…".into(),
                        format!(
                            "Reboot started {}. Uplook will show when it is back online.",
                            time_since(reboot.started_ms)
                        ),
                    );
                }
                if let Some((
                    uplook_recorder::dish_settings::SleepStatus::Asleep {
                        wake_local_label, ..
                    },
                    is_stale,
                )) =
                    uplook_recorder::dish_settings::saved_sleep_status(&folder, id, feed::now_ms())
                {
                    let mut detail =
                        format!("Your dish is asleep on schedule until {wake_local_label}.");
                    if is_stale {
                        detail.push_str(" (Saved sleep schedule may be out of date.)");
                    }
                    return (muted(), format!("Asleep until {wake_local_label}"), detail);
                }
            }
            if quiet {
                return (
                    amber(),
                    "Off or not reporting".into(),
                    "This dish has not reported in over an hour (switched off or quiet).".into(),
                );
            }
            if dish_off {
                return (
                    critical(),
                    "Dish offline".into(),
                    "Your dish failed three consecutive checks through Starlink.".into(),
                );
            }
        }
        match self.source {
            _ if through_starlink => (
                good(),
                "Connected".into(),
                "Connected via Starlink account.".into(),
            ),
            Source::Demo => (
                amber(),
                "Sample data".into(),
                "Showing bundled sample data. Sign in to see your own dish.".into(),
            ),
            Source::Dish if error.is_none() => (
                good(),
                "Local dish".into(),
                "Reading directly from your dish on your home network.".into(),
            ),
            Source::Dish if self.account.is_some() => (
                amber(),
                "Dish unreachable locally".into(),
                error.unwrap_or_else(|| "Could not reach dish locally.".into()),
            ),
            Source::Dish => (
                critical(),
                "Dish unreachable".into(),
                error.unwrap_or_else(|| "Could not reach dish locally.".into()),
            ),
        }
    }

    fn dish_area(&mut self, ui: &mut egui::Ui) {
        let mut switch_dish: Option<String> = None;
        let mut compare = false;
        let rtl = ui.layout().main_dir() == egui::Direction::RightToLeft;
        // Draw icon on the left of the name even inside the wide top bar's right-to-left row.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if let Some(account) = &self.account {
                let ov = account.overview();
                let count = ov.reported_ms.len();
                let loaded = Self::dish_index(&ov);
                let switching = ov.requested_dish_id.is_some() && ov.requested_dish_id != ov.dish;
                let raw_name = |at: usize| ov.dish_names.get(at).and_then(|n| n.as_deref());
                let label_at = |at: usize| format_dish_label(raw_name(at), at);
                let draw_icon = |ui: &mut egui::Ui| {
                    if count > 0 {
                        let (icon_rect, _) =
                            ui.allocate_exact_size(egui::vec2(15.0, 15.0), egui::Sense::hover());
                        dish_icon(ui.painter(), icon_rect, muted());
                    }
                };
                let mut draw_name = |ui: &mut egui::Ui| match count {
                    0 => {}
                    1 => {
                        ui.label(RichText::new(label_at(0)).strong().color(text()).size(13.0));
                    }
                    _ => {
                        let selected = if switching {
                            format!("{} · Switching…", label_at(loaded))
                        } else {
                            label_at(loaded)
                        };
                        egui::ComboBox::from_id_salt("top_dish_picker")
                            .width(if switching { 196.0 } else { 136.0 })
                            .selected_text(selected)
                            .show_ui(ui, |ui| {
                                for at in 0..count {
                                    let item = raw_name(at)
                                        .map(str::to_owned)
                                        .unwrap_or_else(|| format!("Dish {}", at + 1));
                                    if ui.selectable_label(at == loaded, item).clicked() {
                                        switch_dish = ov.dish_ids.get(at).cloned();
                                    }
                                }
                                ui.separator();
                                if ui.selectable_label(false, "Compare dishes").clicked() {
                                    compare = true;
                                }
                            });
                    }
                };
                if rtl {
                    draw_name(ui);
                    draw_icon(ui);
                } else {
                    draw_icon(ui);
                    draw_name(ui);
                }
                drop(ov);
                if switch_dish.is_some() {
                    account.load(switch_dish);
                }
            } else if self.demo.is_some() {
                compare = outlined_button(ui, "Compare dishes").clicked();
            } else if self.login_expired
                && let Some(label) = self.expired.as_ref().and_then(|e| e.dish_label.as_deref())
            {
                let draw_icon = |ui: &mut egui::Ui| {
                    let (icon_rect, _) =
                        ui.allocate_exact_size(egui::vec2(15.0, 15.0), egui::Sense::hover());
                    dish_icon(ui.painter(), icon_rect, muted().gamma_multiply(0.65));
                };
                let draw_label = |ui: &mut egui::Ui| {
                    ui.label(RichText::new(label).color(muted()).size(13.0));
                };
                if rtl {
                    draw_label(ui);
                    draw_icon(ui);
                } else {
                    draw_icon(ui);
                    draw_label(ui);
                }
            }
        });
        if compare {
            self.open_subview(Subview::CompareDishes, Page::Home);
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let (dot_color, status_label, status_hover) = self.status_summary();
        let wide = ui.available_width() >= 860.0;
        let nav_selected = self.subview.map_or(self.page, |(_, ret)| ret);

        let bar = egui::Frame::new()
            .fill(surface_alt())
            .inner_margin(Margin::symmetric(16, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if wide {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        brand_mark(ui, 24.0);
                        ui.label(RichText::new("Uplook").size(16.0).strong().color(text()));
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            for p in [Page::Home, Page::Activity, Page::Network, Page::Settings] {
                                if nav_tab(
                                    ui,
                                    self.subview.is_none() && nav_selected == p,
                                    p.label(),
                                )
                                .clicked()
                                {
                                    self.show_page(p);
                                }
                            }
                        });

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            if self.demo.is_some() {
                                if outlined_button(ui, "Exit demo").clicked() {
                                    self.exit_demo();
                                }
                            } else if self.is_signing_in() {
                                ui.spinner();
                            } else if self.login_expired {
                                if primary_button(ui, "Sign in again").clicked() {
                                    let ctx = ui.ctx().clone();
                                    self.begin_sign_in(&ctx);
                                }
                            } else if self.account.is_none()
                                && primary_button(ui, "Sign in").clicked()
                            {
                                let ctx = ui.ctx().clone();
                                self.begin_sign_in(&ctx);
                            }

                            self.alerts.bell_button(ui, feed::now_ms());
                            status_text(ui, dot_color, &status_label).on_hover_text(&status_hover);
                            self.dish_area(ui);
                        });
                    });
                } else {
                    // Compact 2-row layout for narrow windows (e.g. 720x520) — zero overlap!
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        brand_mark(ui, 22.0);
                        ui.label(RichText::new("Uplook").size(15.0).strong().color(text()));
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            for p in [Page::Home, Page::Activity, Page::Network, Page::Settings] {
                                if nav_tab(
                                    ui,
                                    self.subview.is_none() && nav_selected == p,
                                    p.label(),
                                )
                                .clicked()
                                {
                                    self.show_page(p);
                                }
                            }
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            self.alerts.bell_button(ui, feed::now_ms());
                        });
                    });
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        self.dish_area(ui);
                        status_text(ui, dot_color, &status_label).on_hover_text(&status_hover);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if self.demo.is_some() {
                                if outlined_button(ui, "Exit demo").clicked() {
                                    self.exit_demo();
                                }
                            } else if self.is_signing_in() {
                                ui.spinner();
                            } else if self.login_expired {
                                if primary_button(ui, "Sign in again").clicked() {
                                    let ctx = ui.ctx().clone();
                                    self.begin_sign_in(&ctx);
                                }
                            } else if self.account.is_none()
                                && primary_button(ui, "Sign in").clicked()
                            {
                                let ctx = ui.ctx().clone();
                                self.begin_sign_in(&ctx);
                            }
                        });
                    });
                }

                if let Some(error) = &self.account_error
                    && !self.login_expired
                {
                    ui.add_space(6.0);
                    ui.label(RichText::new(error).color(critical()).size(12.0));
                }
            })
            .response;

        ui.painter().hline(
            bar.rect.x_range(),
            bar.rect.bottom(),
            Stroke::new(1.0, outline().gamma_multiply(0.45)),
        );
    }

    fn expired_banner_inline(&self, ui: &mut egui::Ui) {
        let last = self
            .expired
            .as_ref()
            .and_then(|e| e.loaded_ms)
            .map_or("No readings received yet.".to_owned(), |at| {
                format!("Showing last readings from {}.", time_since(at))
            });
        egui::Frame::new()
            .fill(amber().gamma_multiply(0.12))
            .corner_radius(egui::CornerRadius::same(12))
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Your Starlink login expired")
                        .strong()
                        .color(amber())
                        .size(13.0),
                );
                ui.label(
                    RichText::new(format!(
                        "Background recording has stopped. {last} Use Sign in again in the top bar to reconnect."
                    ))
                    .color(text())
                    .size(12.5),
                );
            });
    }

    fn network_page(&mut self, ui: &mut egui::Ui) {
        if let Some(demo) = &self.demo {
            let main_router = Ok(demo.router_id.clone());
            let router = demo.router.clone();
            let dish_id = demo.dish_id.clone();
            let router_id = demo.router_id.clone();
            let nctx = NetworkContext {
                account: None,
                dish_id: Some(&dish_id),
                dish_name: &demo.dish_name,
                router_id: Some(&router_id),
                dish_reachable: true,
                switching_dish: false,
                login_expired: false,
                fake_mode: false,
                demo_mode: true,
                notifications_off: false,
            };
            if self.network.show(ui, &router, &main_router, &nctx) {
                self.open_subview(Subview::RouterSettings, Page::Network);
            }
            if self.network.take_open_settings() {
                self.page = Page::Settings;
            }
            return;
        }
        if self.login_expired {
            self.expired_banner_inline(ui);
            ui.add_space(10.0);
            if let Some(snap) = &self.expired
                && snap.router.read_ms.is_some()
            {
                let nctx = NetworkContext {
                    account: None,
                    dish_id: None,
                    dish_name: snap.dish_label.as_deref().unwrap_or(""),
                    router_id: None,
                    dish_reachable: false,
                    switching_dish: false,
                    login_expired: true,
                    fake_mode: self.fake_mode,
                    demo_mode: false,
                    notifications_off: false,
                };
                ui.scope(|ui| {
                    ui.set_opacity(0.6);
                    self.network
                        .show(ui, &snap.router, &snap.main_router, &nctx);
                });
            } else {
                empty_signin_state(
                    ui,
                    "Network & Connected Devices",
                    "Use Sign in again in the top bar to view your router, connected devices, signal strength, and monthly device traffic.",
                );
            }
            return;
        }
        let Some(account) = &self.account else {
            sample_data_note(ui);
            ui.add_space(10.0);
            empty_signin_state(
                ui,
                "Network & Connected Devices",
                "Use Sign in in the top bar to inspect your router, connected devices, signal strength, and monthly device traffic.",
            );
            return;
        };
        let (router, main_router, dish_id, dish_name, dish_reachable, switching_dish) = {
            let ov = account.overview();
            let reachable = !ov.dish_unreachable && !ov.dish_quiet && !ov.internet_unreachable;
            let loaded = Self::dish_index(&ov);
            let raw = ov.dish_names.get(loaded).and_then(|n| n.as_deref());
            let name = format_dish_label(raw, loaded);
            let switching = ov.requested_dish_id.is_some() && ov.requested_dish_id != ov.dish;
            (
                ov.router.clone(),
                ov.main_router.clone(),
                ov.dish.clone(),
                name,
                reachable,
                switching,
            )
        };
        let router_id = main_router.as_ref().ok().map(String::as_str);
        let nctx = NetworkContext {
            account: Some(account),
            dish_id: dish_id.as_deref(),
            dish_name: &dish_name,
            router_id,
            dish_reachable,
            switching_dish,
            login_expired: false,
            fake_mode: self.fake_mode,
            demo_mode: false,
            notifications_off: !self.alerts.notification_state().requested(),
        };
        if self.network.show(ui, &router, &main_router, &nctx) {
            self.open_subview(Subview::RouterSettings, Page::Network);
        }
        if self.network.take_open_settings() {
            self.page = Page::Settings;
        }
    }

    fn plan_page(&mut self, ui: &mut egui::Ui) {
        if let Some(demo) = &self.demo {
            self.plan.show(ui, &demo.plan);
            return;
        }
        if self.login_expired {
            self.expired_banner_inline(ui);
            ui.add_space(10.0);
            if let Some(line) = self.expired.as_ref().and_then(|e| e.plan.clone()) {
                ui.scope(|ui| {
                    ui.set_opacity(0.6);
                    self.plan.show(ui, &line);
                });
            } else {
                empty_signin_state(
                    ui,
                    "Service Plan & Data Usage",
                    "No plan data was loaded before your login expired. Use Sign in again in the top bar to view your active plan and billing cycles.",
                );
            }
            return;
        }
        let Some(account) = &self.account else {
            sample_data_note(ui);
            ui.add_space(10.0);
            empty_signin_state(
                ui,
                "Service Plan & Data Usage",
                "Use Sign in in the top bar to view your active plan, billing cycles, and daily data usage.",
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
                ui.label(RichText::new("Starlink named no plan for this dish.").color(muted()));
            }
        }
    }

    fn compare_page(&mut self, ui: &mut egui::Ui) {
        if let Some(demo) = &self.demo {
            let (dishes, days) = &demo.compared;
            self.compare
                .show(ui, dishes, Some(&demo.dish_id), Some(days));
            return;
        }
        if self.login_expired {
            self.expired_banner_inline(ui);
            return;
        }
        let Some(account) = &self.account else {
            empty_signin_state(
                ui,
                "Compare dishes",
                "Use Sign in in the top bar to see your dishes side by side.",
            );
            return;
        };
        let (dishes, chosen) = {
            let overview = account.overview();
            (overview.glances.clone(), overview.dish.clone())
        };
        if let Some(dish) = self.compare.show(ui, &dishes, chosen.as_deref(), None) {
            account.load(Some(dish));
            self.show_page(Page::Home);
        }
    }

    fn speedtest_page(&mut self, ui: &mut egui::Ui) {
        if let Some(demo) = &self.demo {
            let summary = demo.speedtest_summary.clone();
            self.speedtest.show_demo(ui, &summary);
            return;
        }
        if self.login_expired {
            self.expired_banner_inline(ui);
            ui.add_space(10.0);
            empty_signin_state(
                ui,
                "Speed test",
                "Use Sign in again in the top bar to run an on-demand speed test from your router. Note: a speed test can use a few hundred MB of data.",
            );
            return;
        }
        let Some(account) = &self.account else {
            sample_data_note(ui);
            ui.add_space(10.0);
            empty_signin_state(
                ui,
                "Speed test",
                "Use Sign in in the top bar to run an on-demand speed test from your router. Note: a speed test can use a few hundred MB of data.",
            );
            return;
        };
        self.speedtest.show(ui, account);
    }

    fn show_subview(&mut self, ui: &mut egui::Ui, view: Subview, return_to: Page, shown: &Shown) {
        let back_label = format!("< Back to {}", return_to.label());
        if outlined_button(ui, &back_label).clicked() {
            self.subview = None;
            self.page = return_to;
            return;
        }
        ui.add_space(10.0);
        match view {
            Subview::Dish => {
                let (dish_id, dish_name, h3_cell_id, plan) = if let Some(demo) = &self.demo {
                    (
                        Some(demo.dish_id.clone()),
                        demo.dish_name.clone(),
                        None,
                        Some(demo.plan.clone()),
                    )
                } else if let Some(account) = &self.account {
                    let ov = account.overview();
                    let idx = Self::dish_index(&ov);
                    let raw = ov
                        .dish_names
                        .get(idx)
                        .and_then(|n| n.as_deref())
                        .filter(|s| !s.is_empty());
                    let name = format_dish_label(raw, idx);
                    (
                        ov.dish.clone(),
                        name,
                        ov.h3_cell_id.clone(),
                        ov.plan.as_deref().cloned(),
                    )
                } else {
                    (None, "Sample dish".to_owned(), None, None)
                };
                let read = self.account.as_ref().map(|account| {
                    let ov = account.overview();
                    (ov.status_ms, ov.status_failed)
                });
                let loc_ctx = dish::DishLocationContext {
                    read,
                    dish_id: dish_id.as_deref(),
                    dish_name: &dish_name,
                    h3_cell_id: h3_cell_id.as_ref(),
                    plan: plan.as_ref(),
                };
                let mut dish_action = dish::DishAction::None;
                if self.login_expired {
                    self.expired_banner_inline(ui);
                    ui.add_space(10.0);
                    ui.scope(|ui| {
                        ui.set_opacity(0.6);
                        dish_action = dish::show(
                            ui,
                            shown,
                            &mut self.dish_location,
                            &loc_ctx,
                            None,
                            None,
                            None,
                        );
                    });
                } else {
                    if self.account.is_none() && self.source == Source::Demo {
                        sample_data_note(ui);
                        ui.add_space(10.0);
                    }
                    let active_folder = self
                        .demo
                        .as_ref()
                        .map(|d| d.folder.clone())
                        .or_else(|| self.dish_configs_folder());
                    let moved =
                        (self.demo.is_none() && !self.fake_mode).then_some(&mut self.move_card);
                    let firmware = (!self.fake_mode).then_some(&mut self.firmware_card);
                    let energy_panel = active_folder
                        .as_deref()
                        .filter(|_| !self.fake_mode)
                        .map(|f| (&mut self.energy_panel, f));
                    dish_action = dish::show(
                        ui,
                        shown,
                        &mut self.dish_location,
                        &loc_ctx,
                        moved,
                        firmware,
                        energy_panel,
                    );
                }
                match dish_action {
                    dish::DishAction::None => {}
                    dish::DishAction::OpenSettings => {
                        self.open_subview(Subview::DishSettings, Page::Home);
                    }
                    dish::DishAction::OpenSetupHelper => {
                        self.setup_helper.mark_offered(self.demo.is_some());
                        self.open_subview(Subview::SetupHelper, Page::Home);
                    }
                }
            }
            Subview::DishSettings => {
                let (dish_id, dish_name, dish_off_reason, dish_not_answering) = if let Some(demo) =
                    &self.demo
                {
                    (
                        Some(demo.dish_id.clone()),
                        demo.dish_name.clone(),
                        None,
                        false,
                    )
                } else if let Some(account) = &self.account {
                    let ov = account.overview();
                    let off = if ov.internet_unreachable {
                        Some("this computer cannot reach Starlink right now.")
                    } else if ov.dish_quiet {
                        Some("this dish is off or has not reported in over an hour.")
                    } else if ov.dish_unreachable {
                        Some("this dish is offline right now.")
                    } else {
                        None
                    };
                    let not_answering = ov.dish_quiet || ov.dish_unreachable || ov.error.is_some();
                    let dish_idx = Self::dish_index(&ov);
                    let dish_name = ov
                        .dish_names
                        .get(dish_idx)
                        .and_then(|n| n.as_deref())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("Dish {}", dish_idx + 1));
                    (ov.dish.clone(), dish_name, off, not_answering)
                } else {
                    (
                        None,
                        "Dish".into(),
                        Some("not signed in to Starlink."),
                        false,
                    )
                };
                let asleep_owned = if self.account.is_some()
                    && !self.login_expired
                    && dish_not_answering
                    && let Some(folder) = self.dish_configs_folder()
                    && let Some(id) = dish_id.as_deref()
                    && let Some((
                        uplook_recorder::dish_settings::SleepStatus::Asleep {
                            wake_local_label,
                            ..
                        },
                        is_stale,
                    )) = uplook_recorder::dish_settings::saved_sleep_status(
                        &folder,
                        id,
                        feed::now_ms(),
                    ) {
                    Some((wake_local_label, is_stale))
                } else {
                    None
                };
                let asleep_info = asleep_owned.as_ref().map(|(w, s)| (w.as_str(), *s));
                let pending_reboot = self.dish_configs_folder().and_then(|folder| {
                    dish_id.as_deref().and_then(|id| {
                        uplook_recorder::dish_settings::reboot_in_grace(&folder, id, feed::now_ms())
                    })
                });
                let (router_status, client_count, switching_dish) = self
                    .account
                    .as_ref()
                    .map(|a| {
                        let ov = a.overview();
                        let rs = ov
                            .router
                            .status
                            .is_object()
                            .then(|| ov.router.status.clone());
                        let count =
                            (!ov.router.clients.is_empty()).then_some(ov.router.clients.len());
                        let switching =
                            ov.requested_dish_id.is_some() && ov.requested_dish_id != ov.dish;
                        (rs, count, switching)
                    })
                    .unwrap_or((None, None, false));
                let active_alerts = self.alerts.active_dish_alert_keys();
                self.dish_settings.show(
                    ui,
                    self.account.is_some(),
                    self.login_expired,
                    dish_id.as_deref(),
                    &dish_name,
                    asleep_info,
                    if switching_dish {
                        Some("switching dishes…")
                    } else if asleep_info.is_some() {
                        None
                    } else {
                        dish_off_reason
                    },
                    pending_reboot.as_ref(),
                    &shown.status,
                    router_status.as_ref(),
                    &active_alerts,
                    client_count,
                    self.account.as_ref(),
                );
            }
            Subview::RouterSettings => {
                let (
                    dish_id,
                    dish_name,
                    router_id,
                    router_bypass,
                    dish_off_reason,
                    dish_not_answering,
                    waiting_lock,
                    router_status,
                    client_count,
                ) = if let Some(demo) = &self.demo {
                    (
                        Some(demo.dish_id.clone()),
                        demo.dish_name.clone(),
                        Some(demo.router_id.clone()),
                        false,
                        None,
                        false,
                        false,
                        Some(demo.router.status.clone()),
                        Some(
                            demo.router
                                .clients
                                .iter()
                                .filter(|c| uplook_recorder::is_device(c))
                                .count(),
                        ),
                    )
                } else if let Some(account) = &self.account {
                    let ov = account.overview();
                    let off = if ov.internet_unreachable {
                        Some("this computer cannot reach Starlink right now.")
                    } else if ov.dish_quiet {
                        Some("this dish is off or has not reported in over an hour.")
                    } else if ov.dish_unreachable {
                        Some("this dish is offline right now.")
                    } else {
                        None
                    };
                    let not_answering =
                        ov.internet_unreachable || ov.dish_quiet || ov.dish_unreachable;
                    let dish_idx = Self::dish_index(&ov);
                    let dish_name = ov
                        .dish_names
                        .get(dish_idx)
                        .and_then(|n| n.as_deref())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("Dish {}", dish_idx + 1));
                    let bypass = ov
                        .main_router
                        .as_ref()
                        .err()
                        .is_some_and(|m| m.to_ascii_lowercase().contains("bypass"));
                    let rid = ov
                        .main_router
                        .as_ref()
                        .ok()
                        .cloned()
                        .or_else(|| ov.bypassed_router.clone());
                    let rs = ov
                        .router
                        .status
                        .is_object()
                        .then(|| ov.router.status.clone());
                    let count = (!ov.router.clients.is_empty()).then_some(ov.router.clients.len());
                    (
                        ov.dish.clone(),
                        dish_name,
                        rid,
                        bypass,
                        off,
                        not_answering,
                        ov.write_waiting_lock,
                        rs,
                        count,
                    )
                } else {
                    (
                        None,
                        "Dish".into(),
                        None,
                        false,
                        Some("not signed in to Starlink."),
                        false,
                        false,
                        None,
                        None,
                    )
                };
                let asleep_reason = if self.account.is_some()
                    && !self.login_expired
                    && dish_not_answering
                    && let Some(folder) = self.dish_configs_folder()
                    && let Some(id) = dish_id.as_deref()
                    && let Some((
                        uplook_recorder::dish_settings::SleepStatus::Asleep {
                            wake_local_label,
                            ..
                        },
                        _,
                    )) = uplook_recorder::dish_settings::saved_sleep_status(
                        &folder,
                        id,
                        feed::now_ms(),
                    ) {
                    Some(format!("this dish is asleep until {wake_local_label}."))
                } else {
                    None
                };
                let switching_dish = self.account.as_ref().is_some_and(|a| {
                    let ov = a.overview();
                    ov.requested_dish_id.is_some() && ov.requested_dish_id != ov.dish
                });
                let effective_off = if switching_dish {
                    Some("switching dishes…")
                } else {
                    asleep_reason.as_deref().or(dish_off_reason)
                };
                let active_alerts = self.alerts.active_dish_alert_keys();
                let prefs_folder = self.demo.as_ref().map(|d| d.folder.clone()).or_else(|| {
                    self.persist_prefs
                        .then(|| uplook_recorder::folder().ok())
                        .flatten()
                });
                self.router_settings.show(
                    ui,
                    self.account.is_some(),
                    self.login_expired,
                    dish_id.as_deref(),
                    &dish_name,
                    router_id.as_deref(),
                    router_bypass,
                    effective_off,
                    waiting_lock,
                    &shown.status,
                    router_status.as_ref(),
                    &active_alerts,
                    client_count,
                    prefs_folder.as_deref(),
                    self.account.as_ref(),
                );
            }
            Subview::CompareDishes => self.compare_page(ui),
            Subview::Plan => self.plan_page(ui),
            Subview::SpeedTest => self.speedtest_page(ui),
            Subview::Satellites => {
                let (dish_id, dish_name, h3_cell_id, plan, demo_mode) =
                    if let Some(demo) = &self.demo {
                        (
                            Some(demo.dish_id.clone()),
                            demo.dish_name.clone(),
                            None,
                            Some(demo.plan.clone()),
                            true,
                        )
                    } else if let Some(account) = &self.account {
                        let ov = account.overview();
                        let idx = Self::dish_index(&ov);
                        let raw = ov
                            .dish_names
                            .get(idx)
                            .and_then(|n| n.as_deref())
                            .filter(|s| !s.is_empty());
                        let name = format_dish_label(raw, idx);
                        (
                            ov.dish.clone(),
                            name,
                            ov.h3_cell_id.clone(),
                            ov.plan.as_deref().cloned(),
                            false,
                        )
                    } else {
                        (
                            None,
                            "Sample dish".to_owned(),
                            None,
                            None,
                            self.source == Source::Demo,
                        )
                    };
                let loc = self.dish_location.resolve(
                    dish_id.as_deref(),
                    h3_cell_id.as_ref(),
                    plan.as_ref(),
                );
                let cache_folder = if !demo_mode && !self.fake_mode && self.persist_prefs {
                    uplook_recorder::folder().ok()
                } else {
                    None
                };
                let use_demo_sats = demo_mode || self.account.is_none() || self.fake_mode;
                let sat_ctx = crate::satellites::SatellitesContext {
                    dish_name: &dish_name,
                    location: loc.as_ref(),
                    obstruction_map: shown.map.as_ref(),
                    dish_status: &shown.status,
                    demo_mode: use_demo_sats,
                    cache_folder,
                };
                if matches!(
                    self.satellites.show(ui, &sat_ctx),
                    crate::satellites::SatellitesAction::OpenDishLocation
                ) {
                    self.satellites.set_active(false);
                    self.open_subview(Subview::Dish, Page::Home);
                }
            }
            Subview::SetupHelper => {
                if self.login_expired {
                    self.expired_banner_inline(ui);
                    ui.add_space(10.0);
                    empty_signin_state(
                        ui,
                        "Setup helper",
                        "Use Sign in again in the top bar to carry on where you left off.",
                    );
                    return;
                }
                let mut aim_read = (None, false, MapRead::Idle);
                let (
                    dish_id,
                    dish_name,
                    dish_choices,
                    router_bypass,
                    router,
                    dish_reachable,
                    demo_mode,
                ) = if let Some(demo) = &self.demo {
                    (
                        Some(demo.dish_id.clone()),
                        demo.dish_name.clone(),
                        vec![(demo.dish_id.clone(), demo.dish_name.clone())],
                        false,
                        Some(std::sync::Arc::new(demo.router.clone())),
                        true,
                        true,
                    )
                } else if let Some(account) = &self.account {
                    let ov = account.overview();
                    aim_read = (ov.status_ms, ov.status_failed, ov.map_read);
                    let choices: Vec<(String, String)> = ov
                        .dish_ids
                        .iter()
                        .zip(&ov.dish_names)
                        .enumerate()
                        .map(|(i, (id, n))| (id.clone(), format_dish_label(n.as_deref(), i)))
                        .collect();
                    let idx = Self::dish_index(&ov);
                    let raw = ov
                        .dish_names
                        .get(idx)
                        .and_then(|n| n.as_deref())
                        .filter(|s| !s.is_empty());
                    let name = format_dish_label(raw, idx);
                    let bypass = ov
                        .main_router
                        .as_ref()
                        .err()
                        .is_some_and(|m| m.to_ascii_lowercase().contains("bypass"));
                    (
                        ov.dish.clone(),
                        name,
                        choices,
                        bypass,
                        Some(ov.router.clone()).filter(|router| router.read_ms.is_some()),
                        !ov.dish_unreachable && !ov.dish_quiet && !ov.internet_unreachable,
                        false,
                    )
                } else {
                    (
                        None,
                        "Sample dish".to_owned(),
                        Vec::new(),
                        false,
                        None,
                        true,
                        true,
                    )
                };
                let ctx = crate::setup_helper::SetupHelperContext {
                    account: self.account.as_ref(),
                    dish_id: dish_id.as_deref(),
                    dish_name: &dish_name,
                    dish_choices: &dish_choices,
                    shown,
                    sky: &mut self.sky,
                    router_bypass,
                    router_clients: router.as_ref().map(|router| router.clients.as_slice()),
                    speedtest: self.demo.as_ref().map_or_else(
                        || self.speedtest.summary(),
                        |demo| demo.speedtest_summary.clone(),
                    ),
                    notifications: self.alerts.notification_state().clone(),
                    status_ms: aim_read.0,
                    status_failed: aim_read.1,
                    map_read: aim_read.2,
                    dish_reachable,
                    demo_mode,
                };
                let setup_action = self.setup_helper.show(ui, ctx);
                self.settings.release_step(ui, self.account.as_ref());
                self.setup_helper
                    .set_recorder_problem(self.settings.recorder_problem());
                match setup_action {
                    crate::setup_helper::SetupAction::None => {}
                    crate::setup_helper::SetupAction::Close => {
                        self.setup_helper.on_leave();
                        self.subview = None;
                        self.page = Page::Home;
                    }
                    crate::setup_helper::SetupAction::SelectDish(id) => {
                        if let Some(account) = &self.account {
                            account.load(Some(id));
                        }
                    }
                    crate::setup_helper::SetupAction::OpenRouterSettings => {
                        self.setup_helper.on_leave();
                        self.open_subview(Subview::RouterSettings, Page::Network);
                    }
                    crate::setup_helper::SetupAction::TurnOffRecording => {
                        self.settings.ask_recording_off();
                    }
                    crate::setup_helper::SetupAction::SetNotifications(on) => {
                        self.alerts.set_notifications_enabled(on);
                    }
                    crate::setup_helper::SetupAction::OpenSettings => {
                        self.setup_helper.on_leave();
                        self.subview = None;
                        self.page = Page::Settings;
                    }
                    crate::setup_helper::SetupAction::OpenSpeedTest => {
                        self.setup_helper.on_leave();
                        self.open_subview(Subview::SpeedTest, Page::Home);
                    }
                }
            }
        }
    }
}

pub fn empty_signin_state(ui: &mut egui::Ui, title: &str, body: &str) {
    egui::Frame::new()
        .fill(surface())
        .corner_radius(egui::CornerRadius::same(16))
        .inner_margin(Margin::same(24))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).size(16.0).strong().color(text()));
            ui.add_space(4.0);
            ui.label(RichText::new(body).color(muted()).size(13.5));
        });
}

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
        #[cfg(target_os = "macos")]
        if let Some(win) = &mut self.mac_signin {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
            match win.poll() {
                crate::macos_signin::PollState::Pending => {}
                crate::macos_signin::PollState::Cancelled => {
                    self.mac_signin = None;
                }
                crate::macos_signin::PollState::Completed(session) => {
                    self.mac_signin = None;
                    let ctx = ctx.clone();
                    self.signing_in = Some(login::finish_sign_in(session, move || {
                        ctx.request_repaint()
                    }));
                }
            }
        }
        if let Some(outcome) = self.signing_in.as_ref().and_then(|o| o.try_recv().ok()) {
            self.signing_in = None;
            match outcome {
                Ok(Some(mut login)) => {
                    self.account_error = login.problem.take();
                    self.login_expired = false;
                    self.expired = None;
                    let ctx = ctx.clone();
                    self.account = Some(AccountFeed::start(login, move || ctx.request_repaint()));
                }
                Ok(None) => {}
                Err(error) => self.account_error = Some(error),
            }
        }
        if self
            .account
            .as_ref()
            .is_some_and(|account| account.overview().signed_out)
        {
            if let Some(account) = self.account.take() {
                let live = account.live.read();
                let ov = account.overview();
                let has_dish = !ov.reported_ms.is_empty();
                let dish_label = has_dish.then(|| {
                    let idx = Self::dish_index(&ov);
                    let raw = ov.dish_names.get(idx).and_then(|n| n.as_deref());
                    format_dish_label(raw, idx)
                });
                let bypass = ov
                    .main_router
                    .as_ref()
                    .err()
                    .is_some_and(|m| m.to_ascii_lowercase().contains("bypass"));
                let snap_shown = Shown {
                    samples: live.samples.clone(),
                    events: with_past(&ov.past_events, &live.events),
                    status: live.status.clone(),
                    map: live.obstruction.clone(),
                    skies: ov.skies.clone(),
                };
                self.expired = Some(ExpiredSnapshot {
                    shown: snap_shown,
                    loaded_ms: ov.loaded_ms,
                    dish_label,
                    plan: ov.plan.clone(),
                    router: ov.router.clone(),
                    main_router: ov.main_router.clone(),
                    router_bypass: bypass,
                });
            }
            // The login and the recorder stay: one stray refusal must not end the recording,
            // and signing in again replaces the login for both.
            self.login_expired = true;
            self.account_error = Some("Starlink did not accept the login. Sign in again.".into());
        }
        // Keep any running speed test ticking even when on Home / Activity / Settings!
        self.speedtest.tick(ctx, self.account.as_ref());
        if let Some(rx) = &self.restore_rx {
            match rx.try_recv() {
                Ok(res) => {
                    self.restore_rx = None;
                    if res.is_ok() {
                        let restored_folder = uplook_recorder::folder().ok();
                        if let Some(folder) = &restored_folder {
                            self.theme_mode = load_theme_mode(folder);
                            sync_theme(ctx, self.theme_mode);
                        }
                        self.alerts.reload_after_restore();
                        self.network.reload_after_restore();
                        self.dish_location.use_temp_folder(restored_folder);
                        self.energy_panel = dish::EnergyBatteryPanel::default();
                        self.activity.reset();
                        self.move_card.reset();
                        self.firmware_card.reset();
                        self.compare.reset();
                        self.setup_helper.reload_after_restore();
                    } else {
                        self.alerts.resume_store();
                    }
                    self.settings.finish_restore(res);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.restore_rx = None;
                    self.alerts.resume_store();
                    self.settings
                        .finish_restore(Err("Restore stopped unexpectedly.".into()));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        // Keep any in-flight dish settings write/read finishing even if the user leaves the page (item 8).
        self.dish_settings.poll_background();
        self.router_settings.poll_background();
        if self.settings.poll_release() {
            self.sign_out();
        }

        let minimized = ctx.input(|input| input.viewport().minimized == Some(true));
        // Router is read ONLY while Network page is showing (never on subviews/other tabs).
        let network = self.subview.is_none() && self.page == Page::Network;
        let setup_visible = !minimized && matches!(self.subview, Some((Subview::SetupHelper, _)));
        if !matches!(self.subview, Some((Subview::SetupHelper, _))) {
            self.setup_helper.on_leave();
        }
        if let Some(account) = &self.account {
            let dish = account.dish();
            let visible = setup_visible && self.demo.is_none();
            let aiming =
                self.setup_helper
                    .is_aiming(visible, dish.as_deref(), &account.live.read().status);
            account.set_aiming(aiming);
        }
        let account = self
            .account_shown()
            .or(self.account.as_ref().filter(|_| network));
        if !minimized
            && self.restore_rx.is_none()
            && let Some(account) = account
        {
            ctx.request_repaint_after(account.keep_live(network));
        }
        let sat_visible = !minimized && matches!(self.subview, Some((Subview::Satellites, _)));
        self.satellites.set_active(sat_visible);
        if let Some(mut test) = self.test.take() {
            test.advance(self, ctx);
            self.test = Some(test);
        }
        if let Some(account) = &self.account {
            let d_id = account.dish();
            let d_name = Self::current_dish_name(account);
            self.network.sync_active_dish(d_id.as_deref(), &d_name);
        }
        self.shared.set_demo_active(
            !minimized
                && self.source == Source::Demo
                && self.account.is_none()
                && self.demo.is_none(),
        );
        self.network.poll_write();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        sync_theme(ui.ctx(), self.theme_mode);
        if self.needs_setup {
            match self.import_screen.show(ui) {
                crate::import_ui::SetupAction::None => {}
                crate::import_ui::SetupAction::Completed => {
                    self.needs_setup = false;
                    self.alerts = Alerts::new(self.persist_prefs);
                    self.settings = Settings::new();
                    self.network = Network::default();
                    if !self.persist_prefs {
                        self.network.use_temp_prefs_folder(None);
                    }
                }
                crate::import_ui::SetupAction::EnterDemo => {
                    self.needs_setup = false;
                    self.enter_demo();
                }
            }
            return;
        }
        self.handle_shortcuts(ui.ctx());
        let mut shown = if self.login_expired {
            // Never fall back to sample data after a login expires.
            self.expired
                .as_ref()
                .map_or_else(Shown::default, |e| e.shown.clone())
        } else {
            let shared = self
                .account_shown()
                .map_or(&self.shared, |account| &account.live)
                .clone();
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
            acct_dish_quiet,
            acct_inet_off,
            acct_answered,
        ) = if self.login_expired {
            (
                "expired".to_owned(),
                None,
                None,
                "expired".to_owned(),
                false,
                false,
                false,
                false,
            )
        } else if let Some(account) = self.account_shown() {
            let overview = account.overview();
            shown.skies = overview.skies.clone();
            shown.events = with_past(&overview.past_events, &shown.events);
            let rs = overview.router.status.clone();
            let rid = overview.main_router.as_ref().ok().cloned();
            let rs_ms = overview.router.status_read_ms;
            let key = format!("account:{}", overview.dish.as_deref().unwrap_or("none"));
            let answered = overview.loaded_ms.is_some()
                && overview.dish_offline_streak == 0
                && !overview.dish_unreachable
                && !overview.dish_quiet
                && !overview.internet_unreachable;
            (
                rid.unwrap_or_default(),
                rs.is_object().then_some(rs),
                rs_ms,
                key,
                overview.dish_unreachable,
                overview.dish_quiet,
                overview.internet_unreachable,
                answered,
            )
        } else {
            let key = match self.source {
                Source::Demo => "demo".to_owned(),
                Source::Dish => "local-dish".to_owned(),
            };
            (String::new(), None, None, key, false, false, false, false)
        };
        let router_id = (!router_id.is_empty()).then_some(router_id);
        let now = feed::now_ms();
        let reboot_entry = if let (Some(folder), Some(id)) = (
            self.dish_configs_folder(),
            self.account.as_ref().and_then(AccountFeed::dish),
        ) {
            let acct_err = self
                .account
                .as_ref()
                .is_some_and(|a| a.overview().error.is_some());
            if acct_dish_off || (!acct_inet_off && acct_err) {
                uplook_recorder::dish_settings::mark_reboot_saw_silence(&folder, &id, now);
            } else if acct_answered {
                let up = uplook_cloud::number(&shown.status["deviceState"]["uptimeS"]);
                uplook_recorder::dish_settings::check_reboot_returned(&folder, &id, up, now);
            }
            uplook_recorder::dish_settings::reboot_in_grace(&folder, &id, now)
        } else {
            None
        };
        let reboot_grace = reboot_entry.is_some();
        let asleep_or_grace = reboot_grace
            || matches!(
                self.active_dish_sleep_status(),
                Some((
                    uplook_recorder::dish_settings::SleepStatus::Asleep { .. }
                        | uplook_recorder::dish_settings::SleepStatus::WakeGrace { .. },
                    _
                ))
            );
        let dish_unreachable: Option<bool> = if self.login_expired || asleep_or_grace {
            None
        } else if self.source == Source::Dish && self.account_shown().is_none() {
            Some(self.shared.read().error.is_some())
        } else if acct_dish_off {
            Some(true)
        } else if acct_answered {
            Some(false)
        } else {
            None
        };
        if self.demo.is_none() {
            self.alerts.observe(
                &feed_key,
                &shown.status,
                router_id.as_deref(),
                router_status.as_ref(),
                router_status_read_ms,
                &shown.events,
                dish_unreachable,
                acct_dish_quiet,
                acct_inet_off,
                now,
            );
        }

        let mut pending_sign_out = false;
        let mut pending_restore: Option<(PathBuf, PathBuf, bool)> = None;
        let mut pending_refresh = false;
        let mut pending_subview = None;

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(canvas()).inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                self.top_bar(ui);
                egui::Frame::new()
                    .inner_margin(Margin::symmetric(16, 12))
                    .show(ui, |ui| {
                        if !matches!(self.subview, Some((Subview::Satellites, _))) {
                            self.satellites.set_active(false);
                        }
                        if let Some((view, ret)) = self.subview {
                            self.show_subview(ui, view, ret, &shown);
                            return;
                        }
                        match self.page {
                            Page::Home => {
                                let (
                                    loaded_ms,
                                    loading,
                                    uptime_s,
                                    signal_quality,
                                    account_error,
                                    account_error_detail,
                                    plan,
                                    router_bypass,
                                ) = if self.login_expired {
                                    if let Some(snap) = &self.expired {
                                        (
                                            snap.loaded_ms,
                                            false,
                                            None,
                                            None,
                                            None,
                                            None,
                                            snap.plan.clone(),
                                            snap.router_bypass,
                                        )
                                    } else {
                                        (None, false, None, None, None, None, None, false)
                                    }
                                } else if let Some(a) = &self.account {
                                    let ov = a.overview();
                                    let bypass =
                                        ov.main_router.as_ref().err().is_some_and(|m| {
                                            m.to_ascii_lowercase().contains("bypass")
                                        });
                                    (
                                        ov.loaded_ms,
                                        ov.loading,
                                        ov.uptime_s,
                                        ov.signal_quality,
                                        ov.error.clone(),
                                        ov.error_detail.clone(),
                                        ov.plan.clone(),
                                        bypass,
                                    )
                                } else {
                                    (None, false, None, None, None, None, None, false)
                                };
                                let local_err = self.shared.read().error.clone();
                                let home_asleep = if self.account.is_some()
                                    && !self.login_expired
                                    && (acct_dish_off || acct_dish_quiet || account_error.is_some())
                                    && let Some((
                                        uplook_recorder::dish_settings::SleepStatus::Asleep {
                                            wake_local_label,
                                            ..
                                        },
                                        is_stale,
                                    )) = self.active_dish_sleep_status()
                                {
                                    Some((wake_local_label, is_stale))
                                } else {
                                    None
                                };
                                let restarting_since_ms =
                                    if self.account.is_some() && !self.login_expired {
                                        reboot_entry.as_ref().map(|r| r.started_ms)
                                    } else {
                                        None
                                    };
                                let ctx_info = HomeContext {
                                    signed_in: self.account.is_some(),
                                    demo_mode: self.demo.is_some(),
                                    login_expired: self.login_expired,
                                    local_dish_mode: self.source == Source::Dish,
                                    local_dish_error: local_err.as_deref(),
                                    account_shown: self.account_shown().is_some(),
                                    dish_offline: acct_dish_off
                                        && !acct_dish_quiet
                                        && home_asleep.is_none()
                                        && restarting_since_ms.is_none(),
                                    dish_quiet: acct_dish_quiet
                                        && home_asleep.is_none()
                                        && restarting_since_ms.is_none(),
                                    asleep_until: home_asleep.as_ref().map(|(w, _)| w.as_str()),
                                    asleep_stale: home_asleep.as_ref().is_some_and(|(_, s)| *s),
                                    restarting_since_ms,
                                    internet_unreachable: acct_inet_off,
                                    loaded_ms,
                                    loading,
                                    uptime_s,
                                    signal_quality,
                                    account_error: account_error.as_deref(),
                                    account_error_detail: account_error_detail.as_deref(),
                                    plan: self.demo.as_ref().map(|d| &d.plan).or(plan.as_deref()),
                                    router_bypass,
                                    speedtest: self.demo.as_ref().map_or_else(
                                        || self.speedtest.summary(),
                                        |d| d.speedtest_summary.clone(),
                                    ),
                                };
                                if self.account.is_some()
                                    && !self.login_expired
                                    && self.demo.is_none()
                                    && self.setup_helper.should_offer_after_signin(false)
                                {
                                    egui::Frame::new()
                                        .fill(surface())
                                        .corner_radius(egui::CornerRadius::same(14))
                                        .inner_margin(Margin::symmetric(16, 12))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal_wrapped(|ui| {
                                                ui.spacing_mut().item_spacing.x = 10.0;
                                                ui.vertical(|ui| {
                                                    ui.label(
                                                        RichText::new("Run the setup helper?")
                                                            .strong()
                                                            .color(text())
                                                            .size(14.0),
                                                    );
                                                    ui.label(
                                                        RichText::new(
                                                            "Walk through checking your dish, aiming, sky map, router, speed test, and alerts. Your dish must already be online (new kits are activated in the Starlink app).",
                                                        )
                                                        .color(muted())
                                                        .size(12.0),
                                                    );
                                                });
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        if crate::look::primary_button(
                                                            ui,
                                                            "Start setup helper",
                                                        )
                                                        .clicked()
                                                        {
                                                            self.setup_helper.mark_offered(false);
                                                            pending_subview = Some((
                                                                Subview::SetupHelper,
                                                                Page::Home,
                                                            ));
                                                        }
                                                        if outlined_button(ui, "Skip").clicked() {
                                                            self.setup_helper.mark_offered(false);
                                                        }
                                                    },
                                                );
                                            });
                                        });
                                    ui.add_space(10.0);
                                }
                                match self.overview.show(ui, &shown, &mut self.sky, &ctx_info) {
                                    HomeAction::None => {}
                                    HomeAction::Refresh => pending_refresh = true,
                                    HomeAction::OpenDish => {
                                        pending_subview = Some((Subview::Dish, Page::Home));
                                    }
                                    HomeAction::OpenPlan => {
                                        pending_subview = Some((Subview::Plan, Page::Home));
                                    }
                                    HomeAction::OpenSpeedTest => {
                                        pending_subview = Some((Subview::SpeedTest, Page::Home));
                                    }
                                    HomeAction::OpenSatellites => {
                                        pending_subview = Some((Subview::Satellites, Page::Home));
                                    }
                                }
                            }
                            Page::Activity => {
                                let dish = self
                                    .demo
                                    .as_ref()
                                    .map(|d| d.dish_id.clone())
                                    .or_else(|| self.account.as_ref().and_then(AccountFeed::dish));
                                let dish_name =
                                    self.demo.as_ref().map(|d| d.dish_name.clone()).or_else(|| {
                                        self.account.as_ref().map(Self::current_dish_name)
                                    });
                                let demo_folder = self.demo.as_ref().map(|d| d.folder.as_path());
                                let last_read_ms = self.expired.as_ref().and_then(|e| e.loaded_ms);
                                self.activity.show(
                                    ui,
                                    &shown,
                                    dish.as_deref(),
                                    dish_name.as_deref(),
                                    self.account.is_some() || self.demo.is_some(),
                                    self.login_expired,
                                    last_read_ms,
                                    self.fake_mode,
                                    demo_folder,
                                );
                            }
                            Page::Network => self.network_page(ui),
                            Page::Settings => {
                                let dish_id = self
                                    .demo
                                    .as_ref()
                                    .map(|_| crate::demo::DEMO_DISH_ID.to_owned())
                                    .or_else(|| {
                                        self.account.as_ref().and_then(|a| a.overview().dish.clone())
                                    });
                                let dish_name =
                                    self.demo.as_ref().map(|d| d.dish_name.clone()).or_else(|| {
                                        self.account.as_ref().map(Self::current_dish_name)
                                    });
                                let history_folder = self
                                    .demo
                                    .as_ref()
                                    .map(|d| d.folder.clone())
                                    .or_else(|| uplook_recorder::folder().ok());
                                let plan =
                                    self.demo.as_ref().map(|d| d.plan.clone()).or_else(|| {
                                        self.account
                                            .as_ref()
                                            .and_then(|a| a.overview().plan.clone())
                                            .map(|p| (*p).clone())
                                    });
                                match self.settings.show(
                                    ui,
                                    self.account.is_some(),
                                    self.login_expired,
                                    self.demo.is_some(),
                                    self.persist_prefs,
                                    dish_id.as_deref(),
                                    dish_name.as_deref(),
                                    history_folder.as_deref(),
                                    plan.as_ref(),
                                    &mut self.alerts,
                                    &mut self.theme_mode,
                                    self.account.as_ref(),
                                ) {
                                    SettingsAction::None => {}
                                    SettingsAction::OpenPlan => {
                                        pending_subview = Some((Subview::Plan, Page::Settings));
                                    }
                                    SettingsAction::OpenDishSettings => {
                                        pending_subview =
                                            Some((Subview::DishSettings, Page::Settings));
                                    }
                                    SettingsAction::OpenRouterSettings => {
                                        pending_subview =
                                            Some((Subview::RouterSettings, Page::Settings));
                                    }
                                    SettingsAction::SignOutConfirmed => pending_sign_out = true,
                                    SettingsAction::BeginRestore {
                                        backup_dir,
                                        dst_folder,
                                        include_history,
                                    } => {
                                        pending_restore =
                                            Some((backup_dir, dst_folder, include_history));
                                    }
                                    SettingsAction::EnterDemo => self.enter_demo(),
                                    SettingsAction::ExitDemo => self.exit_demo(),
                                }
                            }
                        }
                    });
            });

        if pending_sign_out {
            self.sign_out();
        }
        if let Some((backup_dir, dst_folder, include_history)) = pending_restore {
            let store_handle = self.account.as_ref().map(AccountFeed::store_handle);
            let alerts_suspend = self.alerts.take_for_restore();
            let (tx, rx) = std::sync::mpsc::channel();
            let ctx = ui.ctx().clone();
            self.restore_rx = Some(rx);
            std::thread::spawn(move || {
                struct ResumeAccount(Option<crate::account::StoreHandle>);
                impl Drop for ResumeAccount {
                    fn drop(&mut self) {
                        if let Some(handle) = &self.0 {
                            handle.resume();
                        }
                    }
                }
                let res = (|| -> Result<String, String> {
                    let _resume_account = if let Some(handle) = store_handle {
                        handle.suspend()?;
                        ResumeAccount(Some(handle))
                    } else {
                        ResumeAccount(None)
                    };
                    alerts_suspend.suspend()?;
                    uplook_recorder::backup::restore_backup(
                        &backup_dir,
                        &dst_folder,
                        include_history,
                    )
                    .map(|report| {
                        let extra = if report.included_history {
                            " and history database"
                        } else {
                            ""
                        };
                        format!(
                            "Restored {} settings files{extra} and reloaded your settings.",
                            report.files.len()
                        )
                    })
                })();
                let _ = tx.send(res);
                ctx.request_repaint();
            });
        }
        if pending_refresh && let Some(account) = &self.account {
            account.load(account.dish());
        }
        if let Some((view, ret)) = pending_subview {
            self.open_subview(view, ret);
        }

        self.alerts.show_popover(ui.ctx(), now);
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        if let (Some(gl), Ok(sky)) = (gl, &self.sky) {
            sky.destroy(gl);
        }
    }
}
