//! Walks the running app through its riskiest parts, the same way on every system.

use crate::app::App;
use eframe::egui::{self, ViewportCommand};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Default)]
pub struct Failures(Arc<AtomicUsize>);

impl Failures {
    pub fn count(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
    fn check(&self, name: &str, passed: bool) {
        println!("{} {name}", if passed { "pass" } else { "FAIL" });
        if !passed {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub struct SelfTest {
    folder: PathBuf,
    failures: Failures,
    step: usize,
    due: Instant,
    recorded: usize,
}

impl SelfTest {
    pub fn new(folder: PathBuf, failures: Failures) -> Self {
        let due = Instant::now() + Duration::from_secs(3);
        Self {
            folder,
            failures,
            step: 0,
            due,
            recorded: 0,
        }
    }

    fn screenshot(&self, ctx: &egui::Context, name: &str) {
        let (path, failures) = (self.folder.join(name), self.failures.clone());
        let label = format!("screenshot {name}");
        let save = move |image: Arc<egui::ColorImage>| {
            let [width, height] = image.resolution().map(|side| side as u32);
            let saved = image::save_buffer(
                &path,
                image.as_raw(),
                width,
                height,
                image::ColorType::Rgba8,
            );
            failures.check(&label, saved.is_ok());
        };
        ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::ScreenshotCallback::new(
            save,
        )));
    }

    pub fn advance(&mut self, app: &App, ctx: &egui::Context) {
        ctx.request_repaint_after(Duration::from_millis(200));
        if Instant::now() < self.due {
            return;
        }
        let check = |name: &str, passed: bool| self.failures.check(name, passed);
        let recorded = app.shared.read().recorded;
        match self.step {
            0 => {
                check("recording started", recorded > 0);
                check("3D view compiled and has a dome", app.sky_ready());
                self.recorded = recorded;
                self.screenshot(ctx, "main.png");
            }
            1 => check("recording goes on", recorded > self.recorded),
            _ => ctx.send_viewport_cmd(ViewportCommand::Close),
        }
        self.step += 1;
        self.due = Instant::now() + Duration::from_secs(3);
    }
}

/// Drives Stage 1 screens against a local fake Starlink (`127.0.0.1`) and saves PNGs.
pub struct PreviewTour {
    folder: PathBuf,
    failures: Failures,
    mode: String,
    step: usize,
    due: Instant,
    retries: usize,
}

impl PreviewTour {
    pub fn new(folder: PathBuf, failures: Failures) -> Self {
        let mode = std::env::var("UPLOOK_PREVIEW_MODE").unwrap_or_else(|_| "speedtest".into());
        Self {
            folder,
            failures,
            mode,
            step: 0,
            due: Instant::now() + Duration::from_millis(1200),
            retries: 0,
        }
    }

    fn check(&self, name: &str, passed: bool) {
        self.failures.check(name, passed);
    }

    fn save(&self, ctx: &egui::Context, name: &str) {
        let path = self.folder.join(name);
        let save = move |image: Arc<egui::ColorImage>| {
            let [width, height] = image.resolution().map(|side| side as u32);
            if let Err(err) = image::save_buffer(
                &path,
                image.as_raw(),
                width,
                height,
                image::ColorType::Rgba8,
            ) {
                eprintln!("failed to save {}: {err}", path.display());
            } else {
                println!("saved {}", path.display());
            }
        };
        ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::ScreenshotCallback::new(
            save,
        )));
    }

    pub fn advance(&mut self, app: &mut App, ctx: &egui::Context) {
        ctx.request_repaint_after(Duration::from_millis(200));
        if Instant::now() < self.due {
            return;
        }
        match self.mode.as_str() {
            "router-alerts" => self.advance_router_alerts(app, ctx),
            "offline" => self.advance_offline(app, ctx),
            "outage" => self.advance_outage(app, ctx),
            "flaky" => self.advance_flaky(app, ctx),
            "plan-small" => self.advance_plan_small(app, ctx),
            "nav-tour" => self.advance_nav_tour(app, ctx, [1080.0, 760.0], ""),
            "nav-narrow" => self.advance_nav_tour(app, ctx, [720.0, 520.0], "narrow_"),
            "signed-out" => self.advance_signed_out(app, ctx),
            "bypass" => self.advance_bypass(app, ctx),
            "state-home" => self.advance_state_home(app, ctx),
            "state-pair" => self.advance_state_pair(app, ctx),
            "expired-after" => self.advance_expired_after(app, ctx),
            "off-quiet-return" => self.advance_off_quiet_return(app, ctx),
            "part3-writes" => self.advance_part3_writes(app, ctx),
            "part3-write-err" => self.advance_part3_write_err(app, ctx),
            "part3-host-safety" => self.advance_part3_host_safety(app, ctx),
            "part3-host-unknown-write" => self.advance_part3_host_unknown_write(app, ctx),
            "part3-restart-save" => self.advance_part3_restart_save(app, ctx),
            "part3-short-list" => self.advance_part3_short_list(app, ctx),
            "part3-dish-switch" => self.advance_part3_dish_switch(app, ctx),
            "part3-long-name" => self.advance_part3_long_name(app, ctx),
            "part4-lock" => self.advance_part4_lock(app, ctx),
            "part4-host-picked" => self.advance_part4_host_picked(app, ctx),
            "part4-rules-ui" => self.advance_part4_rules_ui(app, ctx),
            "part5a-dish-settings-ui" => self.advance_part5a_dish_settings_ui(app, ctx),
            "part5a-dish-settings-write" => self.advance_part5a_dish_settings_write(app, ctx),
            "part5a-dish-switch" => self.advance_part5a_dish_switch(app, ctx),
            "part5a-asleep-ui" => self.advance_part5a_asleep_ui(app, ctx),
            "part5a-leave-mid-change" => self.advance_part5a_leave_mid_change(app, ctx),
            "part5a-overdue-app" => self.advance_part5a_overdue_app(app, ctx),
            "pre5b-reopen" => self.advance_pre5b_reopen(app, ctx),
            "pre5b-answering-asleep" => self.advance_pre5b_answering_asleep(app, ctx),
            "pre5b-switch-mid-write" => self.advance_pre5b_switch_mid_write(app, ctx),
            "part5b-maint" => self.advance_part5b_maint(app, ctx),
            "part5b-ui" => self.advance_part5b_ui(app, ctx),
            "part5b-dish-switch" => self.advance_part5b_dish_switch(app, ctx),
            "part5b-debug-poison" => self.advance_part5b_debug_poison(app, ctx),
            "part5b-maint-switch-banner" => self.advance_part5b_maint_switch_banner(app, ctx),
            "part5b-expired-before-send" => self.advance_part5b_expired_before_send(app, ctx),
            "two-dishes" => self.advance_two_dishes(app, ctx),
            "req-count" => self.advance_req_count(app, ctx),
            _ => self.advance_speedtest(app, ctx),
        }
    }

    fn advance_nav_tour(
        &mut self,
        app: &mut App,
        ctx: &egui::Context,
        size: [f32; 2],
        prefix: &str,
    ) {
        use crate::app::{Page, Subview};
        match self.step {
            0 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(size.into()));
                if !app.fake_ready() {
                    self.due = Instant::now() + Duration::from_millis(300);
                    return;
                }
                self.due = Instant::now() + Duration::from_millis(700);
            }
            1 => {
                self.save(ctx, &format!("{prefix}home.png"));
                self.due = Instant::now() + Duration::from_millis(500);
            }
            2 => {
                app.show_page(Page::Activity);
                self.due = Instant::now() + Duration::from_millis(500);
            }
            3 => {
                self.save(ctx, &format!("{prefix}activity.png"));
                self.due = Instant::now() + Duration::from_millis(500);
            }
            4 => {
                app.show_page(Page::Network);
                self.due = Instant::now() + Duration::from_millis(2000);
            }
            5 => {
                if !app.has_router_status() && self.retries < 35 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(400);
                    return;
                }
                self.save(ctx, &format!("{prefix}network.png"));
                self.due = Instant::now() + Duration::from_millis(500);
            }
            6 => {
                app.show_page(Page::Settings);
                self.due = Instant::now() + Duration::from_millis(500);
            }
            7 => {
                self.save(ctx, &format!("{prefix}settings.png"));
                self.due = Instant::now() + Duration::from_millis(500);
            }
            8 if prefix.is_empty() => {
                app.open_subview(Subview::Dish, Page::Home);
                self.due = Instant::now() + Duration::from_millis(500);
            }
            9 if prefix.is_empty() => {
                self.save(ctx, "subview_dish.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            10 if prefix.is_empty() => {
                app.open_subview(Subview::Plan, Page::Settings);
                self.due = Instant::now() + Duration::from_millis(500);
            }
            11 if prefix.is_empty() => {
                self.save(ctx, "subview_plan.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_signed_out(&mut self, app: &mut App, ctx: &egui::Context) {
        use crate::app::Page;
        match self.step {
            0 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([1080.0, 760.0].into()));
                app.drop_fake_account();
                app.show_page(Page::Home);
                self.due = Instant::now() + Duration::from_millis(1200);
            }
            1 => {
                self.save(ctx, "signed_out_home.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            2 => {
                app.show_page(Page::Activity);
                self.due = Instant::now() + Duration::from_millis(500);
            }
            3 => {
                self.save(ctx, "signed_out_activity.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            4 => {
                app.show_page(Page::Settings);
                self.due = Instant::now() + Duration::from_millis(500);
            }
            5 => {
                self.save(ctx, "signed_out_settings.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_bypass(&mut self, app: &mut App, ctx: &egui::Context) {
        use crate::app::{Page, Subview};
        match self.step {
            0 => {
                if !app.fake_account_loaded() && self.retries < 35 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(300);
                    return;
                }
                app.show_page(Page::Network);
                self.due = Instant::now() + Duration::from_millis(800);
            }
            1 => {
                self.save(ctx, "bypass_network.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            2 => {
                app.open_subview(Subview::SpeedTest, Page::Home);
                self.due = Instant::now() + Duration::from_millis(500);
            }
            3 => {
                self.save(ctx, "bypass_speedtest.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_state_home(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                if !app.offline_state_ready() && self.retries < 80 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(400);
                    return;
                }
                self.due = Instant::now() + Duration::from_millis(500);
            }
            1 => {
                self.save(ctx, "state_home.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_state_pair(&mut self, app: &mut App, ctx: &egui::Context) {
        let wait_ready = std::env::var("UPLOOK_PAIR_WAIT").unwrap_or_default();
        let ready = if wait_ready == "live" {
            app.fake_ready()
        } else {
            app.offline_state_ready()
        };
        let prefix = std::env::var("UPLOOK_PAIR_PREFIX").unwrap_or_else(|_| "state".into());
        match self.step {
            0 => {
                if !ready && self.retries < 120 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(350);
                    return;
                }
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([1080.0, 760.0].into()));
                self.due = Instant::now() + Duration::from_millis(700);
            }
            1 => {
                self.save(ctx, &format!("{prefix}_full.png"));
                self.due = Instant::now() + Duration::from_millis(500);
            }
            2 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([720.0, 520.0].into()));
                self.due = Instant::now() + Duration::from_millis(700);
            }
            3 => {
                self.save(ctx, &format!("{prefix}_small.png"));
                if wait_ready == "live" {
                    ctx.data_mut(|d| {
                        d.insert_temp(egui::Id::unique("preview_scroll_y"), 620.0_f32)
                    });
                    self.due = Instant::now() + Duration::from_millis(600);
                } else {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    return;
                }
            }
            4 => {
                self.save(ctx, &format!("{prefix}_bottom_small.png"));
                ctx.data_mut(|d| d.remove::<f32>(egui::Id::unique("preview_scroll_y")));
                self.due = Instant::now() + Duration::from_millis(400);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_expired_after(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                if !app.fake_ready() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(300);
                    return;
                }
                // Signal external harness to trigger /__expire on fake-starlink.
                println!("PHASE_EVENT=LOADED_READY");
                self.due = Instant::now() + Duration::from_millis(800);
            }
            1 => {
                app.trigger_fake_refresh();
                self.due = Instant::now() + Duration::from_millis(500);
            }
            2 => {
                if !app.is_login_expired() && self.retries < 60 {
                    self.retries += 1;
                    if self.retries.is_multiple_of(5) {
                        app.trigger_fake_refresh();
                    }
                    self.due = Instant::now() + Duration::from_millis(350);
                    return;
                }
                println!("PHASE_EVENT=EXPIRED={}", app.is_login_expired());
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([1080.0, 760.0].into()));
                self.due = Instant::now() + Duration::from_millis(700);
            }
            3 => {
                self.save(ctx, "expired_with_data_full.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            4 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([720.0, 520.0].into()));
                self.due = Instant::now() + Duration::from_millis(700);
            }
            5 => {
                self.save(ctx, "expired_with_data_small.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_part3_writes(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                if !app.fake_ready() {
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                app.show_network_page();
                self.due = Instant::now() + Duration::from_millis(900);
            }
            1 => {
                if app.fake_router_clients().is_none() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(350);
                    return;
                }
                // Screenshot 1: host unknown safety banner locking pausing!
                self.save(ctx, "part3_host_unknown.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            2 => {
                if let Some((dish, _router, clients)) = app.fake_router_clients() {
                    let host_key = crate::network::key(&clients[0]);
                    app.fake_mark_host(&dish, &host_key);
                    if let Some(target) = clients.get(1) {
                        app.fake_open_pause_confirm(target);
                    }
                }
                self.due = Instant::now() + Duration::from_millis(500);
            }
            3 => {
                // Screenshot 2: pause confirmation modal (captured BEFORE sending the write).
                self.save(ctx, "part3_confirm_pause.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            4 => {
                if let Some((dish, router, clients)) = app.fake_router_clients()
                    && let Some(target) = clients.get(1)
                {
                    app.fake_trigger_pause(&dish, &router, target, true);
                }
                self.retries = 0;
                self.due = Instant::now() + Duration::from_millis(600);
            }
            5 => {
                let (busy, msg) = app.fake_write_status();
                if (busy || msg.is_none()) && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                println!("P3_PAUSE={msg:?}");
                self.check(
                    "part3-writes pause confirmed",
                    msg.as_deref()
                        .is_some_and(|m| m.to_lowercase().contains("paused (confirmed")),
                );
                if let Some((_, _, clients)) = app.fake_router_clients() {
                    let paused_102 = clients
                        .iter()
                        .find(|c| c["clientId"].as_u64() == Some(102))
                        .is_some_and(|c| c["blocked"] == true);
                    println!("P3_PAUSED_102={paused_102}");
                    self.check("part3-writes paused_102 true", paused_102);
                }
                // Close modal; open Network main list showing paused device.
                app.fake_open_device(None);
                self.save(ctx, "part3_paused_list.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            6 => {
                if let Some((dish, router, clients)) = app.fake_router_clients()
                    && let Some(target) =
                        clients.iter().find(|c| c["clientId"].as_u64() == Some(102))
                {
                    app.fake_trigger_rename(&dish, &router, target, "Garden Lamp");
                }
                self.retries = 0;
                self.due = Instant::now() + Duration::from_millis(600);
            }
            7 => {
                let (busy, msg) = app.fake_write_status();
                if busy && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                println!("P3_RENAME={msg:?}");
                self.check(
                    "part3-writes rename confirmed",
                    msg.as_deref().is_some_and(|m| m.contains("Garden Lamp")),
                );
                if let Some((_, _, clients)) = app.fake_router_clients()
                    && let Some(target) =
                        clients.iter().find(|c| c["clientId"].as_u64() == Some(102))
                {
                    println!("P3_NAME_102={:?}", target["givenName"].as_str());
                    self.check(
                        "part3-writes name updated",
                        target["givenName"].as_str() == Some("Garden Lamp"),
                    );
                    app.fake_open_device(Some(crate::network::key(target)));
                }
                self.due = Instant::now() + Duration::from_millis(600);
            }
            8 => {
                self.save(ctx, "part3_device_detail.png");
                if let Some((dish, router, clients)) = app.fake_router_clients()
                    && let Some(target) =
                        clients.iter().find(|c| c["clientId"].as_u64() == Some(102))
                {
                    app.fake_trigger_pause(&dish, &router, target, false);
                }
                self.retries = 0;
                self.due = Instant::now() + Duration::from_millis(600);
            }
            9 => {
                let (busy, msg) = app.fake_write_status();
                if busy && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                println!("P3_UNPAUSE={msg:?}");
                self.check(
                    "part3-writes unpause confirmed",
                    msg.as_deref()
                        .is_some_and(|m| m.to_lowercase().contains("unpaused (confirmed")),
                );
                if let Some((_, _, clients)) = app.fake_router_clients() {
                    let paused_102 = clients
                        .iter()
                        .find(|c| c["clientId"].as_u64() == Some(102))
                        .is_some_and(|c| c["blocked"] == true);
                    println!("P3_PAUSED_AFTER_UNPAUSE={paused_102}");
                    self.check("part3-writes unpaused_102 false", !paused_102);
                }
                self.step = 99;
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_part3_write_err(&mut self, app: &mut App, ctx: &egui::Context) {
        let tag = std::env::var("UPLOOK_P3_TAG").unwrap_or_else(|_| "err".into());
        match self.step {
            0 => {
                if !app.fake_ready() {
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                app.show_network_page();
                self.due = Instant::now() + Duration::from_millis(900);
            }
            1 => {
                if app.fake_router_clients().is_none() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(350);
                    return;
                }
                if let Some((dish, router, clients)) = app.fake_router_clients() {
                    app.fake_mark_host(&dish, &crate::network::key(&clients[0]));
                    if let Some(target) = clients.get(1) {
                        app.fake_trigger_pause(&dish, &router, target, true);
                    }
                }
                self.retries = 0;
                self.due = Instant::now() + Duration::from_millis(600);
            }
            2 => {
                let (busy, msg) = app.fake_write_status();
                if (busy || msg.is_none()) && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                println!("P3_ERR_{tag}={msg:?}");
                let lowered = msg.as_deref().unwrap_or("").to_lowercase();
                let expect = std::env::var("UPLOOK_P3_EXPECT").unwrap_or_default();
                if !expect.is_empty() {
                    self.check(
                        &format!("part3-write-err {tag} contains '{expect}'"),
                        lowered.contains(&expect.to_lowercase()),
                    );
                }
                if let Some((_, _, clients)) = app.fake_router_clients() {
                    let paused_102 = clients
                        .iter()
                        .find(|c| c["clientId"].as_u64() == Some(102))
                        .is_some_and(|c| c["blocked"] == true);
                    println!("P3_PAUSED_{tag}={paused_102}");
                    if let Ok(want) = std::env::var("UPLOOK_P3_EXPECT_PAUSED") {
                        let want_bool = want == "true";
                        self.check(
                            &format!("part3-write-err {tag} paused_102={want_bool}"),
                            paused_102 == want_bool,
                        );
                    }
                }
                self.save(ctx, &format!("part3_{tag}.png"));
                self.due = Instant::now() + Duration::from_millis(500);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    /// Tests that every matching host record (WiFi + Ethernet + joined) is protected.
    fn advance_part3_host_safety(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                if !app.fake_ready() {
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                app.show_network_page();
                self.due = Instant::now() + Duration::from_millis(900);
            }
            1 => {
                if app.fake_router_clients().is_none() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(350);
                    return;
                }
                // Set the simulated host LAN IP inside the test so no external env var is needed.
                app.fake_set_host_ip(Some("192.168.1.50"));
                if let Some((dish, _router, clients)) = app.fake_router_clients() {
                    let c101 = clients.iter().find(|c| c["clientId"].as_u64() == Some(101));
                    let c103 = clients.iter().find(|c| c["clientId"].as_u64() == Some(103));
                    if let (Some(a), Some(b)) = (c101, c103) {
                        app.fake_add_join(&dish, crate::network::key(b), crate::network::key(a));
                    }
                    let protected = app.fake_host_keys(&dish, &clients);
                    println!("P3_HOST_KEYS={protected:?}");
                    self.check(
                        "part3-host-safety protects 101, 103, 104",
                        protected.contains(&"101".to_owned())
                            && protected.contains(&"103".to_owned())
                            && protected.contains(&"104".to_owned()),
                    );
                }
                self.due = Instant::now() + Duration::from_millis(500);
            }
            2 => {
                self.save(ctx, "part3_host_twice_fixed.png");
                if let Some((dish, router, clients)) = app.fake_router_clients()
                    && let Some(c104) = clients.iter().find(|c| c["clientId"].as_u64() == Some(104))
                {
                    app.fake_trigger_pause(&dish, &router, c104, true);
                }
                self.retries = 0;
                self.due = Instant::now() + Duration::from_millis(500);
            }
            3 => {
                let (busy, msg) = app.fake_write_status();
                if (busy || msg.is_none()) && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                println!("P3_HOST_104={msg:?}");
                self.check(
                    "part3-host-safety refused 104",
                    msg.as_deref()
                        .is_some_and(|m| m.to_lowercase().contains("refused to pause")),
                );
                if let Some((dish, router, clients)) = app.fake_router_clients()
                    && let Some(c103) = clients.iter().find(|c| c["clientId"].as_u64() == Some(103))
                {
                    app.fake_trigger_pause(&dish, &router, c103, true);
                }
                self.retries = 0;
                self.due = Instant::now() + Duration::from_millis(500);
            }
            4 => {
                let (busy, msg) = app.fake_write_status();
                if (busy || msg.is_none()) && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                println!("P3_HOST_103_JOINED={msg:?}");
                self.check(
                    "part3-host-safety refused joined 103",
                    msg.as_deref()
                        .is_some_and(|m| m.to_lowercase().contains("refused to pause")),
                );
                app.fake_set_host_ip(None);
                self.step = 99;
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    /// Calls `run_device_write` directly with NO known host device and checks it refuses with 0 writes.
    fn advance_part3_host_unknown_write(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                if !app.fake_ready() {
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                app.show_network_page();
                self.due = Instant::now() + Duration::from_millis(900);
            }
            1 => {
                if app.fake_router_clients().is_none() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(350);
                    return;
                }
                if let Some((dish, router, clients)) = app.fake_router_clients()
                    && let Some(c102) = clients.iter().find(|c| c["clientId"].as_u64() == Some(102))
                {
                    app.fake_trigger_pause(&dish, &router, c102, true);
                }
                self.retries = 0;
                self.due = Instant::now() + Duration::from_millis(500);
            }
            2 => {
                let (busy, msg) = app.fake_write_status();
                if (busy || msg.is_none()) && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                println!("P3_HOST_UNKNOWN={msg:?}");
                self.check(
                    "part3-host-unknown refused pause",
                    msg.as_deref().is_some_and(|m| {
                        m.to_lowercase()
                            .contains("doesn't know which connected device")
                    }),
                );
                self.save(ctx, "part3_host_unknown_refused.png");
                self.due = Instant::now() + Duration::from_millis(400);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    /// Reads a complete config (containing disconnected device 109) so it persists to disk (`0600`).
    fn advance_part3_restart_save(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                if !app.fake_ready() {
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                app.show_network_page();
                self.due = Instant::now() + Duration::from_millis(900);
            }
            1 => {
                if app.fake_router_clients().is_none() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(350);
                    return;
                }
                if let Some((dish, router, clients)) = app.fake_router_clients() {
                    app.fake_mark_host(&dish, &crate::network::key(&clients[0]));
                    if let Some(c102) = clients.iter().find(|c| c["clientId"].as_u64() == Some(102))
                    {
                        app.fake_trigger_pause(&dish, &router, c102, true);
                    }
                }
                self.retries = 0;
                self.due = Instant::now() + Duration::from_millis(600);
            }
            2 => {
                let (busy, msg) = app.fake_write_status();
                if (busy || msg.is_none()) && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                println!("P3_RESTART_SAVE={msg:?}");
                self.check("part3-restart-save completed read", msg.is_some());
                self.step = 99;
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    /// Step 1 learns 3 saved devices; step 2 drops one on the router and checks refusal.
    fn advance_part3_short_list(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                if !app.fake_ready() {
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                app.show_network_page();
                self.due = Instant::now() + Duration::from_millis(900);
            }
            1 => {
                if app.fake_router_clients().is_none() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(350);
                    return;
                }
                if let Some((dish, router, clients)) = app.fake_router_clients() {
                    app.fake_mark_host(&dish, &crate::network::key(&clients[0]));
                    if let Some(target) =
                        clients.iter().find(|c| c["clientId"].as_u64() == Some(102))
                    {
                        app.fake_trigger_pause(&dish, &router, target, true);
                    }
                }
                self.retries = 0;
                self.due = Instant::now() + Duration::from_millis(600);
            }
            2 => {
                let (busy, msg) = app.fake_write_status();
                if (busy || msg.is_none()) && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                println!("P3_SHORT_FIRST={msg:?}");
                self.check(
                    "part3-short-list first write confirmed",
                    msg.as_deref()
                        .is_some_and(|m| m.to_lowercase().contains("confirmed")),
                );
                if let Some((dish, router, clients)) = app.fake_router_clients()
                    && let Some(target) =
                        clients.iter().find(|c| c["clientId"].as_u64() == Some(102))
                {
                    app.fake_trigger_pause(&dish, &router, target, false);
                }
                self.retries = 0;
                self.due = Instant::now() + Duration::from_millis(600);
            }
            3 => {
                let (busy, msg) = app.fake_write_status();
                if (busy || msg.is_none()) && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                println!("P3_SHORT_SECOND={msg:?}");
                self.check(
                    "part3-short-list second write warns Kids Tablet",
                    msg.as_deref().is_some_and(|m| m.contains("Kids Tablet")),
                );
                self.save(ctx, "part3_short_list.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    /// Starts a write on Dish 1, immediately switches to Dish 2, verifies Dish 2 is untouched.
    fn advance_part3_dish_switch(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                if !app.fake_ready() {
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                app.show_network_page();
                self.due = Instant::now() + Duration::from_millis(900);
            }
            1 => {
                if app.fake_router_clients().is_none() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(350);
                    return;
                }
                if let Some((dish, router, clients)) = app.fake_router_clients() {
                    app.fake_mark_host(&dish, &crate::network::key(&clients[0]));
                    if let Some(target) =
                        clients.iter().find(|c| c["clientId"].as_u64() == Some(102))
                    {
                        app.fake_trigger_pause(&dish, &router, target, true);
                        app.fake_switch_dish(1);
                    }
                }
                self.retries = 0;
                self.due = Instant::now() + Duration::from_millis(800);
            }
            2 => {
                let (busy, msg) = app.fake_write_status();
                if busy && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                println!("P3_DISH_SWITCH={msg:?}");
                self.save(ctx, "part3_dish_switch.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    /// Tries to rename a device to 65 characters and verifies it is refused before writing.
    fn advance_part3_long_name(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                if !app.fake_ready() {
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                app.show_network_page();
                self.due = Instant::now() + Duration::from_millis(900);
            }
            1 => {
                if app.fake_router_clients().is_none() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(350);
                    return;
                }
                if let Some((dish, router, clients)) = app.fake_router_clients()
                    && let Some(target) =
                        clients.iter().find(|c| c["clientId"].as_u64() == Some(102))
                {
                    let long_name = "A".repeat(65);
                    app.fake_trigger_rename(&dish, &router, target, &long_name);
                }
                self.retries = 0;
                self.due = Instant::now() + Duration::from_millis(500);
            }
            2 => {
                let (busy, msg) = app.fake_write_status();
                if (busy || msg.is_none()) && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                println!("P3_LONG_NAME={msg:?}");
                self.check(
                    "part3-long-name refused > 64 chars",
                    msg.as_deref().is_some_and(|m| m.contains("64")),
                );
                self.save(ctx, "part3_long_name.png");
                self.due = Instant::now() + Duration::from_millis(400);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_part4_lock(&mut self, app: &mut App, ctx: &egui::Context) {
        use crate::app::Page;
        let expect =
            std::env::var("UPLOOK_PREVIEW_LOCK_EXPECT").unwrap_or_else(|_| "release".into());
        match self.step {
            0 => {
                app.show_page(Page::Network);
                if app.fake_router_clients().is_none() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                if let Some((dish, router, clients)) = app.fake_router_clients() {
                    let c101 = clients
                        .iter()
                        .find(|c| c["clientId"].as_u64() == Some(101))
                        .cloned();
                    let c102 = clients
                        .iter()
                        .find(|c| c["clientId"].as_u64() == Some(102))
                        .cloned();
                    if let (Some(c101), Some(c102)) = (c101, c102) {
                        app.fake_mark_host(&dish, &crate::network::key(&c101));
                        app.fake_trigger_pause(&dish, &router, &c102, true);
                        self.due = Instant::now() + Duration::from_millis(250);
                    } else {
                        self.check("part4-lock clients 101 and 102 present", false);
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                        return;
                    }
                } else {
                    self.check("part4-lock router clients loaded", false);
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    return;
                }
            }
            1 => {
                let waiting = app.fake_write_waiting_lock();
                if !waiting && self.retries < 30 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(150);
                    return;
                }
                println!("P4_LOCK_WAITING={waiting}");
                self.check("part4-lock entered waiting state", waiting);
                self.save(ctx, "part4_lock_waiting.png");
                self.retries = 0;
                self.due = Instant::now() + Duration::from_millis(300);
            }
            2 => {
                let (busy, msg) = app.fake_write_status();
                let max_retries = if expect == "timeout" { 160 } else { 40 };
                if (busy || msg.is_none()) && self.retries < max_retries {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                println!("P4_LOCK_DONE={expect} msg={msg:?}");
                match expect.as_str() {
                    "timeout" => {
                        self.check(
                            "part4-lock timed out after 30s with clear message",
                            msg.as_deref()
                                .is_some_and(|m| m.contains("Timed out after 30 seconds")),
                        );
                    }
                    _ => {
                        self.check(
                            "part4-lock completed and confirmed pause",
                            msg.as_deref()
                                .is_some_and(|m| m.to_lowercase().contains("confirmed")),
                        );
                    }
                }
                self.check(
                    "part4-lock cleared waiting flag",
                    !app.fake_write_waiting_lock(),
                );
                self.save(ctx, &format!("part4_lock_{expect}.png"));
                self.due = Instant::now() + Duration::from_millis(300);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    /// Item 6: A picked This Mac counts as known even when NOT connected to that dish.
    /// Manual pause still refuses when no pick exists and none is detected.
    fn advance_part4_host_picked(&mut self, app: &mut App, ctx: &egui::Context) {
        use crate::app::Page;
        match self.step {
            0 => {
                app.show_page(Page::Network);
                if app.fake_router_clients().is_none() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                if let Some((dish, router, clients)) = app.fake_router_clients()
                    && let Some(c102) = clients.iter().find(|c| c["clientId"].as_u64() == Some(102))
                {
                    // Pick a MAC that is NOT connected to this dish.
                    app.fake_mark_host(&dish, "mac:de:ad:be:ef:00:01");
                    app.fake_trigger_pause(&dish, &router, c102, true);
                    self.due = Instant::now() + Duration::from_millis(300);
                } else {
                    self.check("part4-host-picked clients loaded", false);
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    return;
                }
            }
            1 => {
                let (busy, msg) = app.fake_write_status();
                if (busy || msg.is_none()) && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                println!("P4_HOST_PICKED_OFFLINE={msg:?}");
                self.check(
                    "part4-host-picked allowed manual pause when picked host is disconnected",
                    msg.as_deref()
                        .is_some_and(|m| m.to_lowercase().contains("confirmed")),
                );
                self.save(ctx, "part4_host_picked.png");
                self.due = Instant::now() + Duration::from_millis(300);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_part4_rules_ui(&mut self, app: &mut App, ctx: &egui::Context) {
        use crate::app::Page;
        match self.step {
            0 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([1080.0, 760.0].into()));
                app.show_page(Page::Network);
                if app.fake_router_clients().is_none() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                if let (Some(store_dir), Some((dish, router, clients))) = (
                    std::env::var_os("UPLOOK_PREVIEW_STORE_DIR").map(PathBuf::from),
                    app.fake_router_clients(),
                ) && let Some(c102) =
                    clients.iter().find(|c| c["clientId"].as_u64() == Some(102))
                {
                    let now = crate::feed::now_ms();
                    let allow_sched = uplook_core::schedule::Schedule {
                        mode: uplook_core::schedule::ScheduleMode::Allow,
                        windows: vec![uplook_core::schedule::ScheduleWindow {
                            weekdays: vec![0, 1, 2, 3, 4, 5, 6],
                            start_minute: 8 * 60,
                            end_minute: 20 * 60,
                            from_date: None,
                            to_date: None,
                        }],
                    };
                    let always_block = uplook_core::schedule::Schedule {
                        mode: uplook_core::schedule::ScheduleMode::Block,
                        windows: vec![uplook_core::schedule::ScheduleWindow {
                            weekdays: vec![0, 1, 2, 3, 4, 5, 6],
                            start_minute: 0,
                            end_minute: 1440,
                            from_date: None,
                            to_date: None,
                        }],
                    };
                    let gid = uplook_recorder::rules::upsert_group_rule(
                        &store_dir,
                        &dish,
                        Some(&router),
                        None,
                        "Kids devices",
                        vec![crate::network::key(c102), "999".to_owned()],
                        &[
                            (
                                crate::network::key(c102),
                                c102["clientId"].as_u64(),
                                crate::devices::name(c102).to_owned(),
                                c102["macAddress"].as_str().map(str::to_owned),
                            ),
                            (
                                "999".to_owned(),
                                Some(999),
                                "Away Tablet".to_owned(),
                                Some("AA:BB:CC:00:09:99".to_owned()),
                            ),
                        ],
                        10e9,
                        true,
                        uplook_core::data_meter::MeterCycle::Daily,
                        uplook_core::device_group::GroupAllowance::Pooled,
                        Some(2.0 * 3_600_000.0),
                        Some(allow_sched),
                        &clients,
                        now,
                    )
                    .ok();
                    let _ = uplook_recorder::rules::update_rules(&store_dir, |f| {
                        if let Some(d) = f.dishes.get_mut(&dish) {
                            let ck102 = crate::network::key(c102);
                            let own102 = d.ownership.entry(ck102.clone()).or_default();
                            own102.client_key = ck102.clone();
                            own102.client_id = c102["clientId"].as_u64();
                            own102.label = crate::devices::name(c102).to_owned();
                            own102.rule_paused = true;
                            if let Some(g) = &gid {
                                own102.rule_keys = vec![format!("{g}:{ck102}")];
                                if let Some(r) = d.rules.iter_mut().find(|r| {
                                    r.group_id.as_deref() == Some(g) && r.client_key == ck102
                                }) {
                                    r.observed_rx = r.anchor_rx + 3.0e9;
                                    r.observed_tx = r.anchor_tx + 1.2e9;
                                }
                            }
                        }
                    });
                    if let Some(c103) = clients.iter().find(|c| c["clientId"].as_u64() == Some(103))
                    {
                        let ck103 = crate::network::key(c103);
                        let _ = uplook_recorder::rules::upsert_device_rule(
                            &store_dir,
                            &dish,
                            Some(&router),
                            &ck103,
                            c103["clientId"].as_u64(),
                            crate::devices::name(c103),
                            c103["macAddress"].as_str(),
                            5e9,
                            true,
                            uplook_core::data_meter::MeterCycle::Weekly { weekday: 1.0 },
                            None,
                            Some(always_block),
                            true,
                            0.0,
                            0.0,
                            now,
                        );
                        let _ = uplook_recorder::rules::update_rules(&store_dir, |f| {
                            if let Some(d) = f.dishes.get_mut(&dish) {
                                d.pauses.insert(
                                    ck103.clone(),
                                    uplook_core::device_pause::DevicePause {
                                        client_key: ck103,
                                        state: uplook_core::device_pause::PauseState::None,
                                        checked_ms: Some(now),
                                        attempted: None,
                                        error: None,
                                        confirmed_ms: None,
                                        overridden: Some(true),
                                    },
                                );
                            }
                        });
                    }
                }
                app.fake_show_rules(false);
                self.due = Instant::now() + Duration::from_millis(600);
            }
            1 => {
                self.save(ctx, "rules_group_list_1080.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            2 => {
                app.fake_edit_first_group();
                self.due = Instant::now() + Duration::from_millis(500);
            }
            3 => {
                self.save(ctx, "rules_group_edit_1080.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            4 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([720.0, 520.0].into()));
                self.due = Instant::now() + Duration::from_millis(500);
            }
            5 => {
                self.save(ctx, "rules_group_edit_720.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            6 => {
                app.fake_show_rules(false);
                self.due = Instant::now() + Duration::from_millis(500);
            }
            7 => {
                self.save(ctx, "rules_group_list_720.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_part5a_dish_settings_ui(&mut self, app: &mut App, ctx: &egui::Context) {
        use crate::app::Page;
        match self.step {
            0 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([1080.0, 760.0].into()));
                if !app.fake_account_loaded() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                app.show_page(Page::Settings);
                self.due = Instant::now() + Duration::from_millis(500);
            }
            1 => {
                self.save(ctx, "settings_dish_row_1080.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            2 => {
                app.fake_open_dish_settings();
                self.due = Instant::now() + Duration::from_millis(500);
            }
            3 => {
                if !app.fake_dish_settings_loaded() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                self.retries = 0;
                self.save(ctx, "dish_settings_1080.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            4 => {
                app.fake_open_sleep_confirm(true, "23:00", "23:00");
                println!(
                    "P5A_SAME_TIME_ERR={}",
                    app.fake_dish_settings_sleep_error().unwrap_or_default()
                );
                app.fake_open_sleep_confirm(true, "23:00", "06:00");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            5 => {
                self.save(ctx, "dish_settings_sleep_confirm_1080.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            6 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([720.0, 520.0].into()));
                self.due = Instant::now() + Duration::from_millis(500);
            }
            7 => {
                self.save(ctx, "dish_settings_sleep_confirm_720.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            8 => {
                // Re-open clean Dish settings at 720x520 (no modal).
                app.fake_close_dish_settings_confirm();
                app.fake_open_dish_settings();
                self.due = Instant::now() + Duration::from_millis(500);
            }
            9 => {
                if !app.fake_dish_settings_loaded() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                self.retries = 0;
                self.save(ctx, "dish_settings_720.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_part5a_dish_settings_write(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([1080.0, 760.0].into()));
                if !app.fake_account_loaded() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                app.fake_open_dish_settings();
                self.due = Instant::now() + Duration::from_millis(400);
            }
            1 => {
                if app.fake_dish_settings_busy() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                self.retries = 0;
                println!("P5A_LOADED={}", app.fake_dish_settings_loaded());
                let change =
                    std::env::var("UPLOOK_P5A_CHANGE").unwrap_or_else(|_| "snow_on".into());
                let req = match change.as_str() {
                    "snow_on" => crate::account::DishConfigChange::SnowMelt(
                        uplook_cloud::SnowMeltMode::AlwaysOn,
                    ),
                    "sleep_midnight" => crate::account::DishConfigChange::SleepSchedule {
                        enabled: Some(true),
                        start_utc_minutes: Some(0),
                        duration_minutes: Some(360),
                    },
                    "update_9" => crate::account::DishConfigChange::UpdateWindow(9),
                    "defer_on" => crate::account::DishConfigChange::UpdateDeferral(true),
                    _ => crate::account::DishConfigChange::SnowMelt(
                        uplook_cloud::SnowMeltMode::AlwaysOn,
                    ),
                };
                app.fake_dish_settings_write(req);
                self.due = Instant::now() + Duration::from_millis(400);
            }
            2 => {
                if app.fake_dish_settings_busy() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                println!(
                    "P5A_BANNER={}",
                    app.fake_dish_settings_banner().unwrap_or_default()
                );
                self.due = Instant::now() + Duration::from_millis(150);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_part5a_dish_switch(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([1080.0, 760.0].into()));
                if !app.fake_account_loaded() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                app.fake_open_dish_settings();
                self.due = Instant::now() + Duration::from_millis(400);
            }
            1 => {
                if !app.fake_dish_settings_loaded() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                self.retries = 0;
                app.fake_open_sleep_confirm(true, "23:00", "06:00");
                self.due = Instant::now() + Duration::from_millis(300);
            }
            2 => {
                println!(
                    "P5A_CONFIRM_BEFORE_SWITCH={}",
                    app.fake_dish_settings_confirm_open()
                );
                app.fake_switch_dish(1);
                self.due = Instant::now() + Duration::from_millis(600);
            }
            3 => {
                println!(
                    "P5A_CONFIRM_AFTER_SWITCH={}",
                    app.fake_dish_settings_confirm_open()
                );
                self.due = Instant::now() + Duration::from_millis(150);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_part5a_asleep_ui(&mut self, app: &mut App, ctx: &egui::Context) {
        use crate::app::Page;
        match self.step {
            0 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([1080.0, 760.0].into()));
                if !app.fake_account_loaded() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                app.show_page(Page::Home);
                self.due = Instant::now() + Duration::from_millis(600);
            }
            1 => {
                self.save(ctx, "home_asleep_1080.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            2 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([720.0, 520.0].into()));
                self.due = Instant::now() + Duration::from_millis(500);
            }
            3 => {
                self.save(ctx, "home_asleep_720.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            4 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([1080.0, 760.0].into()));
                app.fake_open_dish_settings();
                self.due = Instant::now() + Duration::from_millis(500);
            }
            5 => {
                self.save(ctx, "dish_settings_asleep_1080.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            6 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([720.0, 520.0].into()));
                self.due = Instant::now() + Duration::from_millis(500);
            }
            7 => {
                self.save(ctx, "dish_settings_asleep_720.png");
                self.due = Instant::now() + Duration::from_millis(400);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_part5a_leave_mid_change(&mut self, app: &mut App, ctx: &egui::Context) {
        use crate::app::Page;
        match self.step {
            0 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([1080.0, 760.0].into()));
                if !app.fake_account_loaded() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                app.fake_open_dish_settings();
                self.due = Instant::now() + Duration::from_millis(400);
            }
            1 => {
                if !app.fake_dish_settings_loaded() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                self.retries = 0;
                app.fake_dish_settings_write(crate::account::DishConfigChange::SnowMelt(
                    uplook_cloud::SnowMeltMode::AlwaysOn,
                ));
                // Immediately leave the page for Home while the slow write is in flight.
                app.show_page(Page::Home);
                self.due = Instant::now() + Duration::from_millis(250);
            }
            2 => {
                println!(
                    "P5A_WRITING_WHILE_AWAY={}",
                    app.fake_dish_settings_writing()
                );
                if app.fake_dish_settings_writing() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                app.fake_open_dish_settings();
                self.due = Instant::now() + Duration::from_millis(400);
            }
            3 => {
                println!(
                    "P5A_BANNER={}",
                    app.fake_dish_settings_banner().unwrap_or_default()
                );
                self.due = Instant::now() + Duration::from_millis(150);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_part5a_overdue_app(&mut self, app: &mut App, ctx: &egui::Context) {
        use crate::app::Page;
        match self.step {
            0 => {
                if self.retries == 0
                    && let Some(store_dir) = std::env::var_os("UPLOOK_PREVIEW_STORE_DIR")
                {
                    app.use_temp_alert_store(&PathBuf::from(store_dir));
                }
                app.show_page(Page::Home);
                if !app.offline_state_ready() && self.retries < 120 {
                    if self.retries.is_multiple_of(6) {
                        app.trigger_fake_refresh();
                    }
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(300);
                    return;
                }
                self.retries = 0;
                let (unreach, quiet, loaded) = app.account_status_flags();
                println!("P5A_OVERDUE_APP unreachable={unreach} quiet={quiet} loaded={loaded}");
                self.due = Instant::now() + Duration::from_millis(400);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_pre5b_reopen(&mut self, app: &mut App, ctx: &egui::Context) {
        use crate::app::Page;
        match self.step {
            0 => {
                if !app.fake_account_loaded() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                app.fake_open_dish_settings();
                self.due = Instant::now() + Duration::from_millis(400);
            }
            1 => {
                if !app.fake_dish_settings_loaded() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                self.retries = 0;
                app.fake_dish_settings_write(crate::account::DishConfigChange::SnowMelt(
                    uplook_cloud::SnowMeltMode::AlwaysOn,
                ));
                self.due = Instant::now() + Duration::from_millis(400);
            }
            2 => {
                if app.fake_dish_settings_busy() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                self.retries = 0;
                println!(
                    "PRE5B_BANNER1={}",
                    app.fake_dish_settings_banner().unwrap_or_default()
                );
                // Simulate an external change made in the Starlink app while away.
                if let Some(port) = std::env::var("UPLOOK_FAKE_PORT")
                    .ok()
                    .and_then(|s| s.parse::<u16>().ok())
                    && let Ok(mut sock) = std::net::TcpStream::connect(("127.0.0.1", port))
                {
                    use std::io::{Read, Write};
                    let _ = sock.write_all(
                        b"GET /__set_dish_cfg/ut-fake-001/snowMeltMode/2 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
                    );
                    let mut buf = [0u8; 256];
                    let _ = sock.read(&mut buf);
                }
                app.show_page(Page::Home);
                self.due = Instant::now() + Duration::from_millis(200);
            }
            3 => {
                app.fake_open_dish_settings();
                // Immediately check whether old values stay visible while re-reading!
                println!(
                    "PRE5B_SNOW_WHILE_REREAD={}",
                    app.fake_dish_settings_snow_melt().unwrap_or_default()
                );
                self.due = Instant::now() + Duration::from_millis(400);
            }
            4 => {
                if app.fake_dish_settings_busy() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                println!(
                    "PRE5B_SNOW_AFTER_REOPEN={}",
                    app.fake_dish_settings_snow_melt().unwrap_or_default()
                );
                println!(
                    "PRE5B_BANNER2={}",
                    app.fake_dish_settings_banner().unwrap_or_default()
                );
                self.due = Instant::now() + Duration::from_millis(150);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_pre5b_answering_asleep(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                if !app.fake_account_loaded() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                app.fake_open_dish_settings();
                self.due = Instant::now() + Duration::from_millis(500);
            }
            1 => {
                if app.fake_dish_settings_busy() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                println!("PRE5B_ASLEEP_LOADED={}", app.fake_dish_settings_loaded());
                self.due = Instant::now() + Duration::from_millis(150);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_pre5b_switch_mid_write(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                if !app.fake_account_loaded() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                app.fake_open_dish_settings();
                self.due = Instant::now() + Duration::from_millis(400);
            }
            1 => {
                if !app.fake_dish_settings_loaded() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                self.retries = 0;
                app.fake_dish_settings_write(crate::account::DishConfigChange::SnowMelt(
                    uplook_cloud::SnowMeltMode::AlwaysOn,
                ));
                // Switch to Dish 2 while the change is being sent for Dish 1!
                app.fake_switch_dish(1);
                self.due = Instant::now() + Duration::from_millis(400);
            }
            2 => {
                if app.fake_dish_settings_writing() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                println!(
                    "PRE5B_SWITCH_BANNER={}",
                    app.fake_dish_settings_banner().unwrap_or_default()
                );
                self.due = Instant::now() + Duration::from_millis(150);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_part5b_maint(&mut self, app: &mut App, ctx: &egui::Context) {
        use crate::account::MaintenanceAction;
        match self.step {
            0 => {
                if !app.fake_account_loaded() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                let act_name =
                    std::env::var("UPLOOK_P5B_ACTION").unwrap_or_else(|_| "reboot_dish".into());
                if act_name == "reboot_router" {
                    app.fake_open_router_settings();
                } else {
                    app.fake_open_dish_settings();
                }
                self.due = Instant::now() + Duration::from_millis(400);
            }
            1 => {
                if app.fake_dish_settings_busy() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                self.retries = 0;
                let act_name =
                    std::env::var("UPLOOK_P5B_ACTION").unwrap_or_else(|_| "reboot_dish".into());
                if act_name == "debug" {
                    app.fake_open_debug_preview();
                    println!(
                        "P5B_DEBUG_JSON={}",
                        app.fake_debug_preview_text()
                            .unwrap_or_default()
                            .replace('\n', " ")
                    );
                    self.step = 99;
                    self.due = Instant::now() + Duration::from_millis(150);
                    return;
                }
                if act_name == "reboot_router" {
                    let rid = std::env::var("UPLOOK_P5B_ROUTER")
                        .unwrap_or_else(|_| "Router-fake-001".into());
                    app.fake_router_reboot_run(&rid);
                } else {
                    let action = match act_name.as_str() {
                        "clear_map" => MaintenanceAction::ClearObstructionMap,
                        _ => MaintenanceAction::RebootDish,
                    };
                    app.fake_dish_maint_run(action);
                }
                self.due = Instant::now() + Duration::from_millis(400);
            }
            2 => {
                let busy = app.fake_dish_maint_busy() || app.fake_router_maint_busy();
                if busy && self.retries < 50 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                let banner = app
                    .fake_dish_maint_banner()
                    .or_else(|| app.fake_router_maint_banner())
                    .unwrap_or_default();
                println!("P5B_BANNER={banner}");
                self.due = Instant::now() + Duration::from_millis(150);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_part5b_debug_poison(&mut self, app: &mut App, ctx: &egui::Context) {
        use crate::app::Page;
        match self.step {
            0 => {
                if !app.fake_account_loaded() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                app.show_page(Page::Network);
                self.due = Instant::now() + Duration::from_millis(1000);
            }
            1 => {
                if !app.has_router_status() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(350);
                    return;
                }
                self.retries = 0;
                app.fake_open_dish_settings();
                self.due = Instant::now() + Duration::from_millis(400);
            }
            2 => {
                if app.fake_dish_settings_busy() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                app.fake_open_debug_preview();
                println!(
                    "P5B_DEBUG_JSON={}",
                    app.fake_debug_preview_text()
                        .unwrap_or_default()
                        .replace('\n', " ")
                );
                self.due = Instant::now() + Duration::from_millis(150);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_part5b_maint_switch_banner(&mut self, app: &mut App, ctx: &egui::Context) {
        use crate::account::MaintenanceAction;
        match self.step {
            0 => {
                if !app.fake_account_loaded() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                app.fake_open_dish_settings();
                self.due = Instant::now() + Duration::from_millis(400);
            }
            1 => {
                if !app.fake_dish_settings_loaded() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                self.retries = 0;
                app.fake_dish_maint_run(MaintenanceAction::RebootDish);
                app.fake_switch_dish(1);
                self.due = Instant::now() + Duration::from_millis(400);
            }
            2 => {
                if app.fake_dish_maint_busy() && self.retries < 50 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                println!(
                    "P5B_SWITCH_MAINT_BANNER={}",
                    app.fake_dish_maint_banner().unwrap_or_default()
                );
                self.due = Instant::now() + Duration::from_millis(150);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_part5b_expired_before_send(&mut self, app: &mut App, ctx: &egui::Context) {
        use crate::account::MaintenanceAction;
        match self.step {
            0 => {
                if !app.fake_account_loaded() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                app.fake_open_dish_settings();
                self.due = Instant::now() + Duration::from_millis(400);
            }
            1 => {
                if app.fake_dish_settings_busy() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                // Tell the fake server to expire the login token BEFORE sending the action.
                if let Ok(port_str) = std::env::var("UPLOOK_P5B_PORT")
                    && let Ok(mut stream) =
                        std::net::TcpStream::connect(format!("127.0.0.1:{port_str}"))
                {
                    use std::io::{Read, Write};
                    let _ = stream.write_all(
                        b"GET /__expire HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
                    );
                    let mut buf = [0u8; 512];
                    let _ = stream.read(&mut buf);
                }
                app.trigger_fake_refresh();
                self.retries = 0;
                self.due = Instant::now() + Duration::from_millis(500);
            }
            2 => {
                if !app.fake_login_expired() && self.retries < 25 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                app.fake_dish_maint_run(MaintenanceAction::RebootDish);
                self.due = Instant::now() + Duration::from_millis(400);
            }
            3 => {
                if app.fake_dish_maint_busy() && self.retries < 50 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                println!(
                    "P5B_BANNER={}",
                    app.fake_dish_maint_banner().unwrap_or_default()
                );
                self.due = Instant::now() + Duration::from_millis(150);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_part5b_dish_switch(&mut self, app: &mut App, ctx: &egui::Context) {
        use crate::account::MaintenanceAction;
        match self.step {
            0 => {
                if !app.fake_account_loaded() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                app.fake_open_dish_settings();
                self.due = Instant::now() + Duration::from_millis(400);
            }
            1 => {
                app.fake_dish_open_maint_confirm(MaintenanceAction::RebootDish);
                self.due = Instant::now() + Duration::from_millis(250);
            }
            2 => {
                println!("P5B_CONFIRM_BEFORE={}", app.fake_dish_maint_confirm_open());
                app.fake_switch_dish(1);
                self.due = Instant::now() + Duration::from_millis(600);
            }
            3 => {
                println!("P5B_CONFIRM_AFTER={}", app.fake_dish_maint_confirm_open());
                self.due = Instant::now() + Duration::from_millis(150);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_part5b_ui(&mut self, app: &mut App, ctx: &egui::Context) {
        use crate::account::MaintenanceAction;
        use crate::app::Page;
        match self.step {
            0 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([1080.0, 760.0].into()));
                if !app.fake_account_loaded() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(250);
                    return;
                }
                self.retries = 0;
                app.show_page(Page::Settings);
                self.due = Instant::now() + Duration::from_millis(500);
            }
            1 => {
                self.save(ctx, "settings_5b_rows_1080.png");
                self.due = Instant::now() + Duration::from_millis(400);
            }
            2 => {
                app.fake_open_dish_settings();
                self.due = Instant::now() + Duration::from_millis(500);
            }
            3 => {
                if !app.fake_dish_settings_loaded() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                self.retries = 0;
                // Scroll down to show Maintenance at the bottom of Dish settings.
                ctx.data_mut(|d| {
                    d.insert_temp(egui::Id::unique("preview_scroll_y"), 560.0f32);
                });
                self.due = Instant::now() + Duration::from_millis(400);
            }
            4 => {
                self.save(ctx, "dish_maint_1080.png");
                self.due = Instant::now() + Duration::from_millis(400);
            }
            5 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([720.0, 520.0].into()));
                self.due = Instant::now() + Duration::from_millis(500);
            }
            6 => {
                ctx.data_mut(|d| {
                    d.insert_temp(egui::Id::unique("preview_scroll_y"), 720.0f32);
                });
                self.due = Instant::now() + Duration::from_millis(400);
            }
            7 => {
                self.save(ctx, "dish_maint_720.png");
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([1080.0, 760.0].into()));
                self.due = Instant::now() + Duration::from_millis(400);
            }
            8 => {
                app.fake_dish_open_maint_confirm(MaintenanceAction::RebootDish);
                self.due = Instant::now() + Duration::from_millis(400);
            }
            9 => {
                self.save(ctx, "dish_reboot_confirm_1080.png");
                self.due = Instant::now() + Duration::from_millis(400);
            }
            10 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([720.0, 520.0].into()));
                self.due = Instant::now() + Duration::from_millis(500);
            }
            11 => {
                self.save(ctx, "dish_reboot_confirm_720.png");
                ctx.data_mut(|d| {
                    d.remove::<f32>(egui::Id::unique("preview_scroll_y"));
                });
                self.due = Instant::now() + Duration::from_millis(400);
            }
            12 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([1080.0, 760.0].into()));
                app.fake_open_router_settings();
                self.due = Instant::now() + Duration::from_millis(500);
            }
            13 => {
                self.save(ctx, "router_settings_5b_1080.png");
                self.due = Instant::now() + Duration::from_millis(400);
            }
            14 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([720.0, 520.0].into()));
                self.due = Instant::now() + Duration::from_millis(500);
            }
            15 => {
                self.save(ctx, "router_settings_5b_720.png");
                self.due = Instant::now() + Duration::from_millis(400);
            }
            16 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([1080.0, 760.0].into()));
                app.fake_open_dish_settings();
                app.fake_open_debug_preview();
                self.due = Instant::now() + Duration::from_millis(500);
            }
            17 => {
                self.save(ctx, "debug_preview_1080.png");
                self.due = Instant::now() + Duration::from_millis(400);
            }
            18 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([720.0, 520.0].into()));
                self.due = Instant::now() + Duration::from_millis(500);
            }
            19 => {
                self.save(ctx, "debug_preview_720.png");
                self.due = Instant::now() + Duration::from_millis(400);
            }
            20 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([1080.0, 760.0].into()));
                app.fake_dish_maint_run(MaintenanceAction::RebootDish);
                self.due = Instant::now() + Duration::from_millis(500);
            }
            21 => {
                if app.fake_dish_maint_busy() && self.retries < 40 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                self.retries = 0;
                app.show_page(Page::Home);
                self.due = Instant::now() + Duration::from_millis(600);
            }
            22 => {
                self.save(ctx, "home_restarting_1080.png");
                self.due = Instant::now() + Duration::from_millis(400);
            }
            23 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize([720.0, 520.0].into()));
                self.due = Instant::now() + Duration::from_millis(500);
            }
            24 => {
                self.save(ctx, "home_restarting_720.png");
                self.due = Instant::now() + Duration::from_millis(400);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_off_quiet_return(&mut self, app: &mut App, ctx: &egui::Context) {
        let log_state = |tag: &str, app: &App| {
            let (unreach, quiet, loaded) = app.account_status_flags();
            println!(
                "OQR_STATE={tag} unreachable={unreach} quiet={quiet} loaded={loaded} bell_red={}",
                app.bell_is_red()
            );
            for (kind, src, msg) in app.alert_transition_log() {
                println!("OQR_EVENT={tag} {kind} {src}: {msg}");
            }
            if let Ok(store_dir) = std::env::var("UPLOOK_PREVIEW_STORE_DIR")
                && let Ok(store) = uplook_recorder::Store::open(std::path::Path::new(&store_dir))
                && let Ok(keys) = store.notices("alert-")
            {
                println!("OQR_NOTIFIED={tag} {keys:?}");
            }
        };
        match self.step {
            0 => {
                if let Ok(store_dir) = std::env::var("UPLOOK_PREVIEW_STORE_DIR") {
                    app.use_temp_alert_store(std::path::Path::new(&store_dir));
                }
                if !app.has_loaded_once() && self.retries < 60 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(300);
                    return;
                }
                log_state("ONLINE", app);
                println!("PHASE_EVENT=SET_OFFLINE");
                self.retries = 0;
                self.due = Instant::now() + Duration::from_millis(600);
            }
            1 => {
                let (unreach, _, _) = app.account_status_flags();
                if !unreach && self.retries < 40 {
                    self.retries += 1;
                    app.trigger_fake_refresh();
                    self.due = Instant::now() + Duration::from_millis(450);
                    return;
                }
                log_state("OFFLINE", app);
                self.save(ctx, "oqr_offline.png");
                println!("PHASE_EVENT=SET_QUIET");
                self.retries = 0;
                self.due = Instant::now() + Duration::from_millis(600);
            }
            2 => {
                let (_, quiet, _) = app.account_status_flags();
                if !quiet && self.retries < 30 {
                    self.retries += 1;
                    app.trigger_fake_refresh();
                    self.due = Instant::now() + Duration::from_millis(450);
                    return;
                }
                // Extra refresh while still quiet to confirm no spurious recovery fires.
                app.trigger_fake_refresh();
                self.due = Instant::now() + Duration::from_millis(600);
            }
            3 => {
                log_state("QUIET", app);
                self.save(ctx, "oqr_quiet.png");
                println!("PHASE_EVENT=SET_RETURNED");
                self.retries = 0;
                self.due = Instant::now() + Duration::from_millis(600);
            }
            4 => {
                let (unreach, quiet, _) = app.account_status_flags();
                if (unreach || quiet) && self.retries < 30 {
                    self.retries += 1;
                    app.trigger_fake_refresh();
                    self.due = Instant::now() + Duration::from_millis(450);
                    return;
                }
                log_state("RETURNED", app);
                self.due = Instant::now() + Duration::from_millis(400);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_two_dishes(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                if !app.fake_ready() && self.retries < 35 {
                    self.retries += 1;
                    self.due = Instant::now() + Duration::from_millis(300);
                    return;
                }
                self.due = Instant::now() + Duration::from_millis(600);
            }
            1 => {
                self.save(ctx, "two_dishes_home.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_req_count(&mut self, app: &mut App, ctx: &egui::Context) {
        use crate::app::{Page, Subview};
        match self.step {
            0 => {
                if !app.fake_ready() {
                    self.due = Instant::now() + Duration::from_millis(200);
                    return;
                }
                println!("REQ_PHASE=BASELINE");
                self.due = Instant::now() + Duration::from_millis(250);
            }
            1 => {
                app.show_page(Page::Activity);
                self.due = Instant::now() + Duration::from_millis(250);
            }
            2 => {
                app.show_page(Page::Settings);
                self.due = Instant::now() + Duration::from_millis(250);
            }
            3 => {
                app.open_subview(Subview::Dish, Page::Home);
                self.due = Instant::now() + Duration::from_millis(250);
            }
            4 => {
                app.open_subview(Subview::Plan, Page::Settings);
                self.due = Instant::now() + Duration::from_millis(250);
            }
            5 => {
                app.open_subview(Subview::SpeedTest, Page::Home);
                self.due = Instant::now() + Duration::from_millis(250);
            }
            6 => {
                app.show_page(Page::Home);
                self.due = Instant::now() + Duration::from_millis(250);
                println!("REQ_PHASE=DONE");
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_plan_small(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                if !app.has_plan() {
                    self.retries += 1;
                    if self.retries < 35 {
                        self.due = Instant::now() + Duration::from_millis(300);
                        return;
                    }
                }
                ctx.data_mut(|d| d.insert_temp(egui::Id::unique("preview_tallest_bar"), 1usize));
                app.show_plan_page();
                self.due = Instant::now() + Duration::from_millis(600);
            }
            1 => {
                self.save(ctx, "plan_tall_tooltip_full.png");
                self.due = Instant::now() + Duration::from_millis(400);
            }
            2 => {
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(egui::vec2(720.0, 520.0)));
                self.due = Instant::now() + Duration::from_millis(700);
            }
            3 => {
                self.save(ctx, "plan_tall_tooltip_small.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            _ => {
                ctx.data_mut(|d| d.remove::<usize>(egui::Id::unique("preview_tallest_bar")));
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_router_alerts(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                if !app.fake_ready() {
                    self.due = Instant::now() + Duration::from_millis(300);
                    return;
                }
                app.show_network_page();
                self.due = Instant::now() + Duration::from_millis(2000);
            }
            1 => {
                if !app.has_router_status() {
                    self.retries += 1;
                    if self.retries < 35 {
                        self.due = Instant::now() + Duration::from_millis(400);
                        return;
                    }
                }
                app.open_alerts_popover(true);
                self.due = Instant::now() + Duration::from_millis(600);
            }
            2 => {
                self.save(ctx, "router_alerts_modal.png");
                self.due = Instant::now() + Duration::from_millis(600);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_offline(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                if !app.offline_state_ready() {
                    self.retries += 1;
                    if self.retries < 80 {
                        self.due = Instant::now() + Duration::from_millis(400);
                        return;
                    }
                }
                app.open_alerts_popover(true);
                self.due = Instant::now() + Duration::from_millis(600);
            }
            1 => {
                self.save(ctx, "offline_modal.png");
                self.due = Instant::now() + Duration::from_millis(600);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_outage(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                // Wait long enough for at least 2 history polls (~7s) so new outage arrives.
                if !app.fake_ready() {
                    self.due = Instant::now() + Duration::from_millis(300);
                    return;
                }
                self.due = Instant::now() + Duration::from_millis(8000);
            }
            1 => {
                app.open_alerts_popover(true);
                self.due = Instant::now() + Duration::from_millis(600);
            }
            2 => {
                self.save(ctx, "outage_modal.png");
                self.due = Instant::now() + Duration::from_millis(600);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_flaky(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                if !app.fake_ready() {
                    self.due = Instant::now() + Duration::from_millis(300);
                    return;
                }
                app.show_speedtest_page();
                self.due = Instant::now() + Duration::from_millis(400);
            }
            1 => {
                if !app.start_fake_speedtest() {
                    self.due = Instant::now() + Duration::from_millis(300);
                    return;
                }
                self.due = Instant::now() + Duration::from_millis(400);
            }
            2 => {
                if !app.speedtest_retrying() {
                    self.retries += 1;
                    if self.retries < 60 {
                        self.due = Instant::now() + Duration::from_millis(250);
                        return;
                    }
                }
                self.save(ctx, "speedtest_retrying.png");
                self.due = Instant::now() + Duration::from_millis(400);
            }
            3 => {
                if !app.speedtest_done() {
                    self.due = Instant::now() + Duration::from_millis(300);
                    return;
                }
                self.save(ctx, "speedtest_done.png");
                self.due = Instant::now() + Duration::from_millis(600);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }

    fn advance_speedtest(&mut self, app: &mut App, ctx: &egui::Context) {
        match self.step {
            0 => {
                if !app.fake_ready() {
                    self.due = Instant::now() + Duration::from_millis(300);
                    return;
                }
                self.save(ctx, "overview_alerts.png");
                self.due = Instant::now() + Duration::from_millis(600);
            }
            1 => {
                app.open_alerts_popover(true);
                self.due = Instant::now() + Duration::from_millis(500);
            }
            2 => {
                self.save(ctx, "alerts_popover.png");
                self.due = Instant::now() + Duration::from_millis(600);
            }
            3 => {
                app.open_alerts_popover(false);
                app.show_speedtest_page();
                self.due = Instant::now() + Duration::from_millis(500);
            }
            4 => {
                self.save(ctx, "speedtest_idle.png");
                self.due = Instant::now() + Duration::from_millis(400);
            }
            5 => {
                if !app.start_fake_speedtest() {
                    self.due = Instant::now() + Duration::from_millis(300);
                    return;
                }
                self.due = Instant::now() + Duration::from_millis(400);
            }
            6 => {
                if !app.speedtest_running_with_samples() {
                    self.retries += 1;
                    if self.retries < 60 && !app.speedtest_done() {
                        self.due = Instant::now() + Duration::from_millis(250);
                        return;
                    }
                }
                self.save(ctx, "speedtest_running.png");
                self.due = Instant::now() + Duration::from_millis(500);
            }
            7 => {
                if !app.speedtest_done() {
                    self.due = Instant::now() + Duration::from_millis(300);
                    return;
                }
                self.save(ctx, "speedtest_done.png");
                self.due = Instant::now() + Duration::from_millis(600);
            }
            _ => {
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        self.step += 1;
    }
}
