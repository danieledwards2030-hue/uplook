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
