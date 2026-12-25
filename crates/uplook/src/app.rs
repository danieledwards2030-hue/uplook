use crate::account::{AccountFeed, Router};
use crate::activity::Activity;
use crate::alerts::Alerts;
use crate::dish;
use crate::dish_settings_ui::DishSettingsPage;
use crate::feed::{self, Shared, Source};
use crate::login::{self, Outcome};
use crate::look::{
    AMBER, CANVAS, CRITICAL, GOOD, MUTED, OUTLINE, SURFACE, SURFACE_ALT, TEXT, apply_theme,
    brand_mark, dish_icon, nav_tab, outlined_button, primary_button, sample_data_note, status_text,
    time_since,
};
use crate::network::{Network, NetworkContext};
use crate::overview::{HomeAction, HomeContext, Overview};
use crate::plan::Plan;
use crate::router_settings_ui::RouterSettingsPage;
use crate::selftest::{Failures, PreviewTour, SelfTest};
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
    account: Option<AccountFeed>,
    account_error: Option<String>,
    login_expired: bool,
    expired: Option<ExpiredSnapshot>,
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
        let mut network = Network::default();
        if !persist_prefs {
            network.use_temp_prefs_folder(None);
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
            account,
            account_error: None,
            login_expired: false,
            expired: None,
            source,
            fake_mode,
            test: test_folder.map(|folder| SelfTest::new(folder, failures.clone())),
            tour: preview_folder
                .filter(|_| fake_mode)
                .map(|folder| PreviewTour::new(folder, failures)),
        })
    }

    pub fn sky_ready(&self) -> bool {
        self.sky.as_ref().is_ok_and(Sky::has_points)
    }

    pub fn fake_ready(&self) -> bool {
        self.account
            .as_ref()
            .is_some_and(|a| a.overview().loaded_ms.is_some() && a.overview().main_router.is_ok())
    }

    pub fn fake_account_loaded(&self) -> bool {
        self.account.as_ref().is_some_and(|a| {
            let ov = a.overview();
            ov.loaded_ms.is_some()
                || ov.dish_quiet
                || ov.dish_unreachable
                || ov.internet_unreachable
                || ov.dish.is_some()
        }) || self.login_expired
    }

    pub fn drop_fake_account(&mut self) {
        if self.fake_mode {
            self.account = None;
            self.login_expired = false;
            self.expired = None;
        }
    }

    pub fn alert_transition_log(&self) -> Vec<(String, String, String)> {
        self.alerts.transition_log()
    }

    pub fn bell_is_red(&self) -> bool {
        self.alerts.bell_is_red(feed::now_ms())
    }

    pub fn account_status_flags(&self) -> (bool, bool, bool) {
        if let Some(a) = &self.account {
            let ov = a.overview();
            (ov.dish_unreachable, ov.dish_quiet, ov.loaded_ms.is_some())
        } else {
            (false, false, false)
        }
    }

    pub fn is_login_expired(&self) -> bool {
        self.login_expired
    }

    pub fn trigger_fake_refresh(&self) {
        if self.fake_mode
            && let Some(a) = &self.account
        {
            let chosen = a.overview().chosen;
            a.load(chosen);
        }
    }

    pub fn use_temp_alert_store(&mut self, folder: &std::path::Path) {
        if self.fake_mode {
            self.alerts.use_temp_store(folder);
        }
    }

    pub fn has_loaded_once(&self) -> bool {
        self.account
            .as_ref()
            .is_some_and(|a| a.overview().loaded_ms.is_some())
    }

    pub fn fake_router_clients(&self) -> Option<(String, String, Vec<serde_json::Value>)> {
        let a = self.account.as_ref()?;
        let ov = a.overview();
        let dish = ov.dish.clone()?;
        let router = ov.main_router.as_ref().ok()?.clone();
        let clients: Vec<_> = ov
            .router
            .clients
            .iter()
            .filter(|c| uplook_recorder::is_device(c))
            .cloned()
            .collect();
        if clients.is_empty() {
            None
        } else {
            Some((dish, router, clients))
        }
    }

    pub fn fake_mark_host(&mut self, dish_id: &str, client_key: &str) {
        if self.fake_mode {
            self.network
                .set_host_for_dish(dish_id, Some(client_key.to_owned()));
        }
    }

    pub fn fake_open_pause_confirm(&mut self, client: &serde_json::Value) {
        if self.fake_mode {
            self.network.open_pause_confirm(client);
        }
    }

    pub fn fake_trigger_pause(
        &mut self,
        dish_id: &str,
        router_id: &str,
        client: &serde_json::Value,
        paused: bool,
    ) {
        if self.fake_mode
            && let Some(a) = &self.account
        {
            self.network
                .trigger_pause_write(a, dish_id, router_id, client, paused);
        }
    }

    pub fn fake_write_waiting_lock(&self) -> bool {
        self.account
            .as_ref()
            .is_some_and(|a| a.overview().write_waiting_lock)
    }

    pub fn fake_show_rules(&mut self, open_form: bool) {
        if self.fake_mode {
            if let Some(dir) =
                std::env::var_os("UPLOOK_PREVIEW_STORE_DIR").map(std::path::PathBuf::from)
            {
                self.network.use_temp_prefs_folder(Some(dir));
            }
            let live = self
                .fake_router_clients()
                .map(|(_, _, c)| c)
                .unwrap_or_default();
            let host = crate::device_prefs::detect_host_identity();
            let dish_id = self.fake_router_clients().map(|(d, _, _)| d);
            let prefs = dish_id
                .as_deref()
                .and_then(|d| {
                    std::env::var_os("UPLOOK_PREVIEW_STORE_DIR")
                        .map(std::path::PathBuf::from)
                        .map(|dir| crate::device_prefs::DevicePrefs::load(Some(&dir)).dish(d))
                })
                .unwrap_or_default();
            let hk = crate::device_prefs::host_key_set(
                &live,
                &host,
                prefs.host_client_key.as_deref(),
                &prefs.joined,
            );
            self.network.fake_show_rules(open_form, &live, &hk);
        }
    }

    pub fn fake_edit_first_group(&mut self) {
        if self.fake_mode
            && let Some((dish, _, _)) = self.fake_router_clients()
        {
            if let Some(dir) =
                std::env::var_os("UPLOOK_PREVIEW_STORE_DIR").map(std::path::PathBuf::from)
            {
                self.network.use_temp_prefs_folder(Some(dir));
            }
            self.network.fake_edit_first_group(&dish);
        }
    }

    pub fn fake_trigger_rename(
        &mut self,
        dish_id: &str,
        router_id: &str,
        client: &serde_json::Value,
        new_name: &str,
    ) {
        if self.fake_mode
            && let Some(a) = &self.account
        {
            self.network
                .trigger_rename_write(a, dish_id, router_id, client, new_name);
        }
    }

    pub fn fake_open_device(&mut self, client_key: Option<String>) {
        if self.fake_mode {
            self.network.open_device_by_key(client_key);
        }
    }

    pub fn fake_write_status(&self) -> (bool, Option<String>) {
        (
            self.network.is_write_in_flight(),
            self.network.last_write_message().map(str::to_owned),
        )
    }

    pub fn fake_add_join(&mut self, dish_id: &str, from_key: String, to_key: String) {
        if self.fake_mode {
            self.network.add_join_for_dish(dish_id, from_key, to_key);
        }
    }

    pub fn fake_set_host_ip(&mut self, ip: Option<&str>) {
        if self.fake_mode {
            crate::device_prefs::set_fake_host_ip_override(ip.map(str::to_owned));
        }
    }

    pub fn fake_host_keys(&mut self, dish_id: &str, clients: &[serde_json::Value]) -> Vec<String> {
        let mut keys: Vec<_> = self
            .network
            .host_keys_for_dish(dish_id, clients)
            .into_iter()
            .collect();
        keys.sort();
        keys
    }

    pub fn fake_switch_dish(&self, index: usize) {
        if self.fake_mode
            && let Some(a) = &self.account
        {
            a.load(index);
        }
    }

    pub fn open_alerts_popover(&mut self, open: bool) {
        self.alerts.set_open(open);
    }

    pub fn show_page(&mut self, page: Page) {
        self.page = page;
        self.subview = None;
    }

    pub fn open_subview(&mut self, view: Subview, return_to: Page) {
        if view == Subview::DishSettings {
            let dish_id = self.account.as_ref().and_then(AccountFeed::dish);
            let dish_name = self.active_dish_name();
            self.dish_settings.on_open(dish_id.as_deref(), &dish_name);
        } else if view == Subview::RouterSettings {
            let dish_id = self.account.as_ref().and_then(AccountFeed::dish);
            let dish_name = self.active_dish_name();
            self.router_settings.on_open(dish_id.as_deref(), &dish_name);
        }
        self.subview = Some((view, return_to));
    }

    pub fn fake_open_dish_settings(&mut self) {
        if self.fake_mode {
            self.open_subview(Subview::DishSettings, Page::Settings);
        }
    }

    pub fn fake_open_router_settings(&mut self) {
        if self.fake_mode {
            self.open_subview(Subview::RouterSettings, Page::Settings);
        }
    }

    pub fn fake_dish_maint_run(&mut self, action: crate::account::MaintenanceAction) {
        if self.fake_mode {
            if let Some(a) = &self.account {
                let uptime = uplook_cloud::number(&a.live.read().status["deviceState"]["uptimeS"]);
                self.dish_settings.trigger_fake_maint(a, action, uptime);
            } else if self.login_expired {
                self.dish_settings.set_maint_expired_before_send();
            }
        }
    }

    pub fn fake_dish_maint_busy(&self) -> bool {
        self.dish_settings.is_maint_busy()
    }

    pub fn fake_dish_maint_banner(&self) -> Option<String> {
        self.dish_settings
            .last_maint_banner_text()
            .map(str::to_owned)
    }

    pub fn fake_dish_open_maint_confirm(&mut self, action: crate::account::MaintenanceAction) {
        if self.fake_mode {
            self.dish_settings.open_fake_maint_confirm(action);
        }
    }

    pub fn fake_dish_maint_confirm_open(&self) -> bool {
        self.dish_settings.has_maint_confirm_open()
    }

    pub fn fake_router_reboot_run(&mut self, router_id: &str) {
        if self.fake_mode
            && let Some(a) = &self.account
            && let Some(dish_id) = a.dish()
        {
            let dish_name = self.active_dish_name();
            self.router_settings
                .trigger_fake_reboot(a, &dish_id, &dish_name, router_id);
        }
    }

    pub fn fake_router_maint_busy(&self) -> bool {
        self.router_settings.is_busy()
    }

    pub fn fake_router_maint_banner(&self) -> Option<String> {
        self.router_settings.last_banner_text().map(str::to_owned)
    }

    pub fn fake_open_debug_preview(&mut self) {
        if self.fake_mode {
            let dish_status = self
                .account
                .as_ref()
                .map(|a| a.live.read().status.clone())
                .unwrap_or(Value::Null);
            let (router_status, client_count) = self
                .account
                .as_ref()
                .map(|a| {
                    let ov = a.overview();
                    let rs = ov
                        .router
                        .status
                        .is_object()
                        .then(|| ov.router.status.clone());
                    let count = (!ov.router.clients.is_empty()).then_some(ov.router.clients.len());
                    (rs, count)
                })
                .unwrap_or((None, None));
            let alerts = self.alerts.active_dish_alert_keys();
            self.dish_settings.open_fake_debug_preview(
                &dish_status,
                router_status.as_ref(),
                &alerts,
                client_count,
            );
        }
    }

    pub fn fake_debug_preview_text(&self) -> Option<String> {
        self.dish_settings.debug_preview_text().map(str::to_owned)
    }

    pub fn fake_login_expired(&self) -> bool {
        self.login_expired
    }

    pub fn fake_dish_settings_loaded(&self) -> bool {
        self.dish_settings.has_loaded()
    }

    pub fn fake_dish_settings_busy(&self) -> bool {
        self.dish_settings.is_busy()
    }

    pub fn fake_dish_settings_banner(&self) -> Option<String> {
        self.dish_settings.last_banner_text().map(str::to_owned)
    }

    pub fn fake_dish_settings_write(&mut self, change: crate::account::DishConfigChange) {
        if self.fake_mode
            && let Some(a) = &self.account
        {
            self.dish_settings.trigger_fake_write(a, change);
        }
    }

    pub fn fake_open_sleep_confirm(&mut self, enabled: bool, start_local: &str, wake_local: &str) {
        if self.fake_mode {
            self.dish_settings
                .open_fake_sleep_confirm(enabled, start_local, wake_local);
        }
    }

    pub fn fake_dish_settings_writing(&self) -> bool {
        self.dish_settings.is_writing()
    }

    pub fn fake_dish_settings_sleep_error(&self) -> Option<String> {
        self.dish_settings.fake_sleep_error().map(str::to_owned)
    }

    pub fn fake_dish_settings_confirm_open(&self) -> bool {
        self.dish_settings.has_confirm_open()
    }

    pub fn fake_close_dish_settings_confirm(&mut self) {
        if self.fake_mode {
            self.dish_settings.close_fake_confirm();
        }
    }

    pub fn fake_dish_settings_snow_melt(&self) -> Option<String> {
        self.dish_settings.fake_snow_melt()
    }

    pub fn show_speedtest_page(&mut self) {
        self.open_subview(Subview::SpeedTest, Page::Home);
    }

    pub fn show_network_page(&mut self) {
        self.show_page(Page::Network);
    }

    pub fn has_plan(&self) -> bool {
        self.account
            .as_ref()
            .is_some_and(|a| a.overview().plan.is_some())
    }

    pub fn show_plan_page(&mut self) {
        self.open_subview(Subview::Plan, Page::Home);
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

    pub fn has_router_status(&self) -> bool {
        self.account
            .as_ref()
            .is_some_and(|a| a.overview().router.status_read_ms.is_some())
    }

    pub fn offline_state_ready(&self) -> bool {
        self.account.as_ref().is_some_and(|a| {
            let ov = a.overview();
            ov.dish_unreachable || ov.internet_unreachable || ov.dish_quiet
        }) || self.login_expired
    }

    fn account_shown(&self) -> Option<&AccountFeed> {
        self.account
            .as_ref()
            .filter(|_| self.source == Source::Demo || self.shared.is_silent())
    }

    fn begin_sign_in(&mut self, ctx: &egui::Context) {
        self.account_error = None;
        // Keep any expired-login snapshot and message visible until sign-in actually succeeds.
        let ctx = ctx.clone();
        self.signing_in = Some(login::sign_in(move || ctx.request_repaint()));
    }

    fn sign_out(&mut self) {
        self.account = None;
        self.login_expired = false;
        self.expired = None;
        if !self.fake_mode {
            login::sign_out();
        }
    }

    fn current_dish_name(account: &AccountFeed) -> String {
        let ov = account.overview();
        ov.dish_names
            .get(ov.chosen)
            .and_then(|n| n.as_deref())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Dish {}", ov.chosen + 1))
    }

    fn active_dish_name(&self) -> String {
        self.account
            .as_ref()
            .map(Self::current_dish_name)
            .unwrap_or_else(|| "Dish".into())
    }

    fn dish_configs_folder(&self) -> Option<PathBuf> {
        if self.fake_mode {
            std::env::var_os("UPLOOK_PREVIEW_STORE_DIR").map(PathBuf::from)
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
        let error = self.shared.read().error.clone();
        let through_starlink = self.account_shown().is_some();
        if self.login_expired {
            return (
                AMBER,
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
                    AMBER,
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
                        MUTED,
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
                    return (MUTED, format!("Asleep until {wake_local_label}"), detail);
                }
            }
            if quiet {
                return (
                    AMBER,
                    "Off or not reporting".into(),
                    "This dish has not reported in over an hour (switched off or quiet).".into(),
                );
            }
            if dish_off {
                return (
                    CRITICAL,
                    "Dish offline".into(),
                    "Your dish failed three consecutive checks through Starlink.".into(),
                );
            }
        }
        match self.source {
            _ if through_starlink => (
                GOOD,
                "Connected".into(),
                "Connected via Starlink account.".into(),
            ),
            Source::Demo => (
                AMBER,
                "Sample data".into(),
                "Showing bundled sample data. Sign in to see your own dish.".into(),
            ),
            Source::Dish if error.is_none() => (
                GOOD,
                "Local dish".into(),
                "Reading directly from your dish on your home network.".into(),
            ),
            Source::Dish if self.account.is_some() => (
                AMBER,
                "Dish unreachable locally".into(),
                error.unwrap_or_else(|| "Could not reach dish locally.".into()),
            ),
            Source::Dish => (
                CRITICAL,
                "Dish unreachable".into(),
                error.unwrap_or_else(|| "Could not reach dish locally.".into()),
            ),
        }
    }

    fn dish_area(&mut self, ui: &mut egui::Ui) {
        let mut switch_dish: Option<usize> = None;
        let rtl = ui.layout().main_dir() == egui::Direction::RightToLeft;
        // Draw icon on the left of the name even inside the wide top bar's right-to-left row.
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if let Some(account) = &self.account {
                let ov = account.overview();
                let count = ov.reported_ms.len();
                let chosen = ov.chosen;
                let raw_name = |at: usize| ov.dish_names.get(at).and_then(|n| n.as_deref());
                let label_at = |at: usize| format_dish_label(raw_name(at), at);
                let draw_icon = |ui: &mut egui::Ui| {
                    if count > 0 {
                        let (icon_rect, _) =
                            ui.allocate_exact_size(egui::vec2(15.0, 15.0), egui::Sense::hover());
                        dish_icon(ui.painter(), icon_rect, MUTED);
                    }
                };
                let mut draw_name = |ui: &mut egui::Ui| match count {
                    0 => {}
                    1 => {
                        ui.label(RichText::new(label_at(0)).strong().color(TEXT).size(13.0));
                    }
                    _ => {
                        ui.add_enabled_ui(!ov.loading, |ui| {
                            egui::ComboBox::from_id_salt("top_dish_picker")
                                .width(136.0)
                                .selected_text(label_at(chosen))
                                .show_ui(ui, |ui| {
                                    for at in 0..count {
                                        let item = raw_name(at)
                                            .map(str::to_owned)
                                            .unwrap_or_else(|| format!("Dish {}", at + 1));
                                        if ui.selectable_label(at == chosen, item).clicked() {
                                            switch_dish = Some(at);
                                        }
                                    }
                                });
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
                if let Some(dish) = switch_dish {
                    account.load(dish);
                }
            } else if self.login_expired
                && let Some(label) = self.expired.as_ref().and_then(|e| e.dish_label.as_deref())
            {
                let draw_icon = |ui: &mut egui::Ui| {
                    let (icon_rect, _) =
                        ui.allocate_exact_size(egui::vec2(15.0, 15.0), egui::Sense::hover());
                    dish_icon(ui.painter(), icon_rect, MUTED.gamma_multiply(0.65));
                };
                let draw_label = |ui: &mut egui::Ui| {
                    ui.label(RichText::new(label).color(MUTED).size(13.0));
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
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let (dot_color, status_label, status_hover) = self.status_summary();
        let wide = ui.available_width() >= 860.0;
        let nav_selected = self.subview.map_or(self.page, |(_, ret)| ret);

        let bar = egui::Frame::new()
            .fill(SURFACE_ALT)
            .inner_margin(Margin::symmetric(16, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if wide {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        brand_mark(ui, 24.0);
                        ui.label(RichText::new("Uplook").size(16.0).strong().color(TEXT));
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
                            if self.signing_in.is_some() {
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
                        ui.label(RichText::new("Uplook").size(15.0).strong().color(TEXT));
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
                            if self.signing_in.is_some() {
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
                    ui.label(RichText::new(error).color(CRITICAL).size(12.0));
                }
            })
            .response;

        ui.painter().hline(
            bar.rect.x_range(),
            bar.rect.bottom(),
            Stroke::new(1.0, OUTLINE.gamma_multiply(0.45)),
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
            .fill(AMBER.gamma_multiply(0.12))
            .corner_radius(egui::CornerRadius::same(12))
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new("Your Starlink login expired")
                        .strong()
                        .color(AMBER)
                        .size(13.0),
                );
                ui.label(
                    RichText::new(format!(
                        "Background recording has stopped. {last} Use Sign in again in the top bar to reconnect."
                    ))
                    .color(TEXT)
                    .size(12.5),
                );
            });
    }

    fn network_page(&mut self, ui: &mut egui::Ui) {
        if self.login_expired {
            self.expired_banner_inline(ui);
            ui.add_space(10.0);
            if let Some(snap) = &self.expired
                && snap.router.read_ms.is_some()
            {
                let nctx = NetworkContext {
                    account: None,
                    dish_id: None,
                    router_id: None,
                    dish_reachable: false,
                    login_expired: true,
                    fake_mode: self.fake_mode,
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
        let (router, main_router, dish_id, dish_reachable) = {
            let ov = account.overview();
            let reachable = !ov.dish_unreachable && !ov.dish_quiet && !ov.internet_unreachable;
            (
                ov.router.clone(),
                ov.main_router.clone(),
                ov.dish.clone(),
                reachable,
            )
        };
        let router_id = main_router.as_ref().ok().map(String::as_str);
        let nctx = NetworkContext {
            account: Some(account),
            dish_id: dish_id.as_deref(),
            router_id,
            dish_reachable,
            login_expired: false,
            fake_mode: self.fake_mode,
        };
        if self.network.show(ui, &router, &main_router, &nctx) {
            self.open_subview(Subview::RouterSettings, Page::Network);
        }
    }

    fn plan_page(&mut self, ui: &mut egui::Ui) {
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
                ui.label(RichText::new("Starlink named no plan for this dish.").color(MUTED));
            }
        }
    }

    fn speedtest_page(&mut self, ui: &mut egui::Ui) {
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
                let mut open_settings = false;
                if self.login_expired {
                    self.expired_banner_inline(ui);
                    ui.add_space(10.0);
                    ui.scope(|ui| {
                        ui.set_opacity(0.6);
                        open_settings = dish::show(ui, shown);
                    });
                } else {
                    if self.account.is_none() && self.source == Source::Demo {
                        sample_data_note(ui);
                        ui.add_space(10.0);
                    }
                    open_settings = dish::show(ui, shown);
                }
                if open_settings {
                    self.open_subview(Subview::DishSettings, Page::Home);
                }
            }
            Subview::DishSettings => {
                let (dish_id, dish_name, dish_off_reason, dish_not_answering) =
                    if let Some(account) = &self.account {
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
                            ov.dish_quiet || ov.dish_unreachable || ov.error.is_some();
                        let dish_name = ov
                            .dish_names
                            .get(ov.chosen)
                            .and_then(|n| n.as_deref())
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("Dish {}", ov.chosen + 1));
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
                let (router_status, client_count) = self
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
                        (rs, count)
                    })
                    .unwrap_or((None, None));
                let active_alerts = self.alerts.active_dish_alert_keys();
                self.dish_settings.show(
                    ui,
                    self.account.is_some(),
                    self.login_expired,
                    dish_id.as_deref(),
                    &dish_name,
                    asleep_info,
                    if asleep_info.is_some() {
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
                    dish_off_reason,
                    waiting_lock,
                    router_status,
                    client_count,
                ) = if let Some(account) = &self.account {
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
                    let dish_name = ov
                        .dish_names
                        .get(ov.chosen)
                        .and_then(|n| n.as_deref())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("Dish {}", ov.chosen + 1));
                    let rid = ov.main_router.as_ref().ok().cloned();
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
                        off,
                        ov.write_waiting_lock,
                        rs,
                        count,
                    )
                } else {
                    (
                        None,
                        "Dish".into(),
                        None,
                        Some("not signed in to Starlink."),
                        false,
                        None,
                        None,
                    )
                };
                let active_alerts = self.alerts.active_dish_alert_keys();
                self.router_settings.show(
                    ui,
                    self.account.is_some(),
                    self.login_expired,
                    dish_id.as_deref(),
                    &dish_name,
                    router_id.as_deref(),
                    dish_off_reason,
                    waiting_lock,
                    &shown.status,
                    router_status.as_ref(),
                    &active_alerts,
                    client_count,
                    self.account.as_ref(),
                );
            }
            Subview::Plan => self.plan_page(ui),
            Subview::SpeedTest => self.speedtest_page(ui),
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
                    let raw = ov.dish_names.get(ov.chosen).and_then(|n| n.as_deref());
                    format_dish_label(raw, ov.chosen)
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
            self.login_expired = true;
            if !self.fake_mode {
                login::sign_out();
            }
            self.account_error = Some("Starlink did not accept the login. Sign in again.".into());
        }
        // Keep any running speed test ticking even when on Home / Activity / Settings!
        self.speedtest.tick(ctx, self.account.as_ref());
        // Keep any in-flight dish settings write/read finishing even if the user leaves the page (item 8).
        self.dish_settings.poll_background();
        self.router_settings.poll_background();

        let minimized = ctx.input(|input| input.viewport().minimized == Some(true));
        // Router is read ONLY while Network page is showing (never on subviews/other tabs).
        let network = self.subview.is_none() && self.page == Page::Network;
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
        self.network.poll_write();
        if let Some(mut tour) = self.tour.take() {
            tour.advance(self, ctx);
            self.tour = Some(tour);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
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

        let mut pending_sign_out = false;
        let mut pending_refresh = None;
        let mut pending_subview = None;

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(CANVAS).inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                self.top_bar(ui);
                egui::Frame::new()
                    .inner_margin(Margin::symmetric(16, 12))
                    .show(ui, |ui| {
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
                                    chosen,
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
                                            0,
                                        )
                                    } else {
                                        (None, false, None, None, None, None, None, false, 0)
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
                                        ov.chosen,
                                    )
                                } else {
                                    (None, false, None, None, None, None, None, false, 0)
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
                                    plan: plan.as_deref(),
                                    router_bypass,
                                    speedtest: self.speedtest.summary(),
                                };
                                match self.overview.show(ui, &shown, &mut self.sky, &ctx_info) {
                                    HomeAction::None => {}
                                    HomeAction::Refresh => pending_refresh = Some(chosen),
                                    HomeAction::OpenDish => {
                                        pending_subview = Some((Subview::Dish, Page::Home));
                                    }
                                    HomeAction::OpenPlan => {
                                        pending_subview = Some((Subview::Plan, Page::Home));
                                    }
                                    HomeAction::OpenSpeedTest => {
                                        pending_subview = Some((Subview::SpeedTest, Page::Home));
                                    }
                                }
                            }
                            Page::Activity => {
                                let dish = self.account.as_ref().and_then(AccountFeed::dish);
                                let last_read_ms = self.expired.as_ref().and_then(|e| e.loaded_ms);
                                self.activity.show(
                                    ui,
                                    &shown,
                                    dish.as_deref(),
                                    self.account.is_some(),
                                    self.login_expired,
                                    last_read_ms,
                                    self.fake_mode,
                                );
                            }
                            Page::Network => self.network_page(ui),
                            Page::Settings => {
                                let dish_name = self.account.as_ref().map(Self::current_dish_name);
                                let plan = self
                                    .account
                                    .as_ref()
                                    .and_then(|a| a.overview().plan.clone());
                                match self.settings.show(
                                    ui,
                                    self.account.is_some(),
                                    self.login_expired,
                                    dish_name.as_deref(),
                                    plan.as_deref(),
                                    &mut self.alerts,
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
                                }
                            }
                        }
                    });
            });

        if pending_sign_out {
            self.sign_out();
        }
        if let Some(dish) = pending_refresh
            && let Some(account) = &self.account
        {
            account.load(dish);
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
