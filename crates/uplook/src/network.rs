//! The router, what is connected to it, and how much each device uses.

use crate::account::Router;
use crate::charts::{Chart, Range, Reduce};
use crate::devices::{band, first, kind, maker, name};
use crate::events::{alerts, local, row as event_row};
use crate::look::{
    AMBER, CRITICAL, DOWN, GOOD, MUTED, OUTLINE, SURFACE_ALT, TEXT, card, duration, fact,
    outlined_button, status_text, time_since,
};
use crate::overview::{DOWNLOAD, UPLOAD};
use eframe::egui::{self, Color32, RichText, Sense, Stroke};
use serde_json::Value;
use uplook_cloud::number;
use uplook_core::alert_definitions::AlertSource;
use uplook_core::client_rates::{throughput_mbps, usage_key};
use uplook_core::client_totals::ClientTotal;
use uplook_recorder::is_device;

/// Devices are read about every fifteen seconds. Longer than two misses is a gap.
const GAP_MS: f64 = 50_000.0;
/// Background chatter makes a device look idle for a few seconds at a time.
const IDLE_AFTER_S: f64 = 30.0;
/// Where each column of the list starts, as a share of its width.
const COLUMNS: [f32; 6] = [0.0, 0.42, 0.61, 0.72, 0.83, 1.0];

#[derive(Default)]
pub struct Network {
    /// The device opened, by the key its use is kept under.
    opened: Option<String>,
}

pub fn key(client: &Value) -> String {
    usage_key(client["clientId"].as_u64(), client["macAddress"].as_str())
}

/// Download and upload, by the router's own average of the last fifteen seconds.
pub fn rates(client: &Value) -> (f64, f64) {
    (
        throughput_mbps(&client["rxStats"]),
        throughput_mbps(&client["txStats"]),
    )
}

fn bytes(count: f64) -> String {
    match count {
        ..1e6 => format!("{:.0} KB", count / 1e3),
        ..1e9 => format!("{:.0} MB", count / 1e6),
        ..1e12 => format!("{:.2} GB", count / 1e9),
        _ => format!("{:.2} TB", count / 1e12),
    }
}

fn signal(client: &Value) -> Option<(String, Color32)> {
    if client["iface"] == "ETH" {
        return Some(("wired".into(), GOOD));
    }
    let dbm = number(&client["signalStrength"]).filter(|dbm| *dbm != 0.0)?;
    let (word, color) = match dbm {
        _ if dbm > -55.0 => ("excellent", GOOD),
        _ if dbm > -67.0 => ("good", GOOD),
        _ if dbm > -75.0 => ("fair", AMBER),
        _ => ("weak", CRITICAL),
    };
    Some((format!("{word}, {dbm:.0} dBm"), color))
}

fn about(client: &Value) -> String {
    let made_by = client["macAddress"].as_str().and_then(maker);
    let parts: Vec<_> = [kind(name(client)), made_by]
        .into_iter()
        .flatten()
        .collect();
    if parts.is_empty() {
        "Unknown device".into()
    } else {
        parts.join(", ")
    }
}

impl Network {
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        router: &Router,
        main_router: &Result<String, String>,
    ) {
        let is_bypass = main_router
            .as_ref()
            .err()
            .is_some_and(|msg| msg.to_ascii_lowercase().contains("bypass"));
        if is_bypass {
            egui::ScrollArea::vertical().show(ui, |ui| {
                card(ui, "Router is in bypass mode", |ui| {
                    ui.label(
                        RichText::new(
                            "Your Starlink router is passing traffic straight through to another \
                             router, so connected devices and Wi-Fi stats cannot be listed here.",
                        )
                        .color(TEXT)
                        .size(13.0),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Manage devices and Wi-Fi settings on your own router instead.",
                        )
                        .color(MUTED)
                        .size(12.5),
                    );
                });
            });
            return;
        }
        if let Some(problem) = &router.problem {
            ui.label(RichText::new(problem).color(CRITICAL));
        }
        let Some(read_ms) = router.read_ms else {
            if router.problem.is_none() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Asking your router").color(MUTED));
                });
            }
            return;
        };
        let opened = self
            .opened
            .as_ref()
            .and_then(|opened| router.clients.iter().find(|client| key(client) == *opened));
        egui::ScrollArea::vertical().show(ui, |ui| {
            if let Some(client) = opened {
                if outlined_button(ui, "< Back to Network").clicked() {
                    self.opened = None;
                }
                ui.add_space(10.0);
                device(ui, router, client);
                return;
            }
            // It has left the network.
            self.opened = None;
            let devices: Vec<_> = router.clients.iter().filter(|c| is_device(c)).collect();
            card(
                ui,
                &format!("Connected devices ({})", devices.len()),
                |ui| {
                    let source_note = if router.clients_from_status {
                        "From router status fallback."
                    } else {
                        "From router client list."
                    };
                    let read = format!(
                        "Read {}. Speeds are 15-second averages. {source_note}",
                        time_since(read_ms)
                    );
                    ui.label(RichText::new(read).color(MUTED).size(12.5));
                    ui.add_space(6.0);
                    if devices.is_empty() {
                        let others = router.clients.len();
                        let text = format!(
                            "Your router lists no devices, only {others} of its own mesh entries. \
                         That is right if nothing is using this Starlink's WiFi or cable now."
                        );
                        ui.label(RichText::new(text).color(AMBER));
                        if !router.clients_diag.is_empty() {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(
                                    "Details (counts and roles only — no names, addresses, or IDs):",
                                )
                                .color(MUTED)
                                .size(11.5),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&router.clients_diag)
                                        .color(MUTED)
                                        .monospace()
                                        .size(11.5),
                                )
                                .selectable(true),
                            );
                        }
                        return;
                    }
                    self.list(ui, router, devices);
                },
            );
            ui.add_space(12.0);
            card(ui, "Router", |ui| about_router(ui, router));
            away(ui, router);
            nodes(ui, router);
            ui.add_space(12.0);
            card(ui, "Router log", |ui| log(ui, router));
        });
    }

    fn list(&mut self, ui: &mut egui::Ui, router: &Router, mut devices: Vec<&Value>) {
        let busy = |client: &Value| {
            let (down, up) = rates(client);
            down + up
        };
        devices.sort_by(|a, b| {
            let busier = busy(b).total_cmp(&busy(a));
            busier.then_with(|| name(a).to_lowercase().cmp(&name(b).to_lowercase()))
        });
        let compact = ui.available_width() < 760.0;
        cells(ui, 26.0, false, |at, ui| {
            let title = if compact {
                ["Device", "Connection", "Down", "Up", "Month"][at]
            } else {
                [
                    "Device",
                    "Connection",
                    "Down, Mbps",
                    "Up, Mbps",
                    "This month",
                ][at]
            };
            ui.label(RichText::new(title).color(MUTED).size(11.5).strong());
        });
        for client in devices {
            let (down, up) = rates(client);
            let month = router.use_of(&key(client));
            let paused = client["blocked"] == true;
            let id = ui.scope_id().with(("device", key(client)));
            let hovered = ui.ctx().pointer_hover_pos().is_some_and(|pos| {
                ui.ctx()
                    .data(|d| d.get_temp::<egui::Rect>(id))
                    .is_some_and(|rect| rect.contains(pos))
            });
            let shown = cells(ui, 44.0, hovered, |at, ui| {
                let words = |ui: &mut egui::Ui, text: String, color: Color32| {
                    ui.add(
                        egui::Label::new(RichText::new(text).color(color))
                            .truncate()
                            .selectable(false),
                    );
                };
                match at {
                    0 => {
                        words(ui, name(client).into(), Color32::WHITE);
                        words(ui, about(client), MUTED);
                    }
                    1 => {
                        words(
                            ui,
                            band(client["iface"].as_str().unwrap_or("")).into(),
                            TEXT,
                        );
                        if paused {
                            words(ui, "Paused".into(), AMBER);
                        } else if client["iface"] != "ETH"
                            && let Some((signal, color)) = signal(client)
                        {
                            words(ui, signal, color);
                        }
                    }
                    2 => words(ui, format!("{down:.1}"), DOWNLOAD.color),
                    3 => words(ui, format!("{up:.1}"), UPLOAD.color),
                    _ => words(
                        ui,
                        month.map_or("—".into(), |month| bytes(month.rx_bytes + month.tx_bytes)),
                        TEXT,
                    ),
                }
            });
            ui.ctx().data_mut(|d| d.insert_temp(id, shown));
            let response = ui
                .interact(shown, id, Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name(client)));
            if response.has_focus() {
                let edge = Stroke::new(1.5, DOWN);
                ui.painter()
                    .rect_stroke(shown, 10, edge, egui::StrokeKind::Inside);
            }
            if response.clicked() {
                self.opened = Some(key(client));
            }
        }
        ui.add_space(6.0);
        ui.label(
            RichText::new(router.counted_since())
                .color(MUTED)
                .size(12.0),
        );
    }
}

/// One row of the list, cell by cell. Returns where it is.
fn cells(
    ui: &mut egui::Ui,
    height: f32,
    highlighted: bool,
    mut cell: impl FnMut(usize, &mut egui::Ui),
) -> egui::Rect {
    let size = egui::vec2(ui.available_width(), height);
    let (row, _) = ui.allocate_exact_size(size, Sense::hover());
    if highlighted {
        ui.painter().rect_filled(row, 10.0, SURFACE_ALT);
    }
    let edge = |share: f32| row.left() + row.width() * share;
    for (at, pair) in COLUMNS.windows(2).enumerate() {
        let place = egui::Rect::from_x_y_ranges(
            edge(pair[0]) + 8.0..=edge(pair[1]) - 8.0,
            row.top() + 4.0..=row.bottom() - 4.0,
        );
        // Not a scope, which would move the next row up under this one.
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(place));
        ui.spacing_mut().item_spacing.y = 2.0;
        cell(at, &mut ui);
    }
    ui.painter().hline(
        row.x_range(),
        row.bottom() + 1.0,
        Stroke::new(1.0, OUTLINE.gamma_multiply(0.35)),
    );
    row
}

fn about_router(ui: &mut egui::Ui, router: &Router) {
    let status = &router.status;
    if !status.is_object() {
        ui.label(RichText::new("Your router has not reported its status yet.").color(MUTED));
        return;
    }
    // Warnings & alerts stay directly visible on the page.
    alerts(ui, status, AlertSource::Router);

    // Radio temperatures stay directly visible on the page.
    let mut radios = Vec::new();
    for radio in router.radios["radioStats"].as_array().into_iter().flatten() {
        let heat = &radio["thermalStatus"];
        let Some(temp) = number(&heat["temp2"]).or_else(|| number(&heat["temp"])) else {
            continue;
        };
        let allowed = number(&heat["dutyCycle"]).unwrap_or(100.0);
        let (text, color) = if allowed < 100.0 {
            (format!("{temp:.0} °C, slowed to {allowed:.0}%"), CRITICAL)
        } else {
            (format!("{temp:.0} °C"), TEXT)
        };
        let band_name = band(radio["band"].as_str().unwrap_or(""));
        radios.push((format!("{band_name} radio"), text, color));
    }
    if !radios.is_empty() {
        ui.add_space(8.0);
        in_columns(ui, &radios);
    }
    if let Some(why) = &router.radios_problem {
        ui.add_space(4.0);
        let text = "Radio temperatures are not available through your account.";
        ui.label(RichText::new(text).color(MUTED).size(12.0))
            .on_hover_text(format!("The router refused: {why}"));
    }

    // Technical facts tucked neatly behind Details.
    let info = &status["deviceInfo"];
    let owned = |value: &Value| value.as_str().unwrap_or("—").to_owned();
    let mut facts = vec![
        ("Hardware".to_owned(), owned(&info["hardwareVersion"]), TEXT),
        ("Firmware".into(), owned(&info["softwareVersion"]), TEXT),
        ("Country".into(), owned(&info["countryCode"]), TEXT),
    ];
    if let Some(up) = number(&status["deviceState"]["uptimeS"]) {
        facts.push(("Uptime".into(), duration(up), TEXT));
    }
    if let Some(ms) = number(&status["popPingLatencyMs"]).filter(|ms| *ms > 0.0) {
        facts.push(("Latency to Starlink".into(), format!("{ms:.0} ms"), TEXT));
        let lost = number(&status["popPingDropRate5m"]).unwrap_or(0.0) * 100.0;
        let color = if lost < 1.0 { GOOD } else { AMBER };
        facts.push((
            "Pings lost, last 5 min".into(),
            format!("{lost:.1}%"),
            color,
        ));
    }
    ui.add_space(8.0);
    egui::CollapsingHeader::new(RichText::new("Details").color(MUTED).size(12.5))
        .id_salt("router_details")
        .default_open(false)
        .show(ui, |ui| {
            ui.add_space(4.0);
            in_columns(ui, &facts);
        });
}

fn in_columns(ui: &mut egui::Ui, facts: &[(String, String, Color32)]) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 32.0;
        ui.columns(2, |columns| {
            for (at, (label, value, color)) in facts.iter().enumerate() {
                fact(&mut columns[at % 2], label, value, *color);
            }
        });
    });
}

/// Devices counted this month that are not connected now.
fn away(ui: &mut egui::Ui, router: &Router) {
    let here: Vec<_> = router.clients.iter().map(key).collect();
    let away: Vec<_> = router
        .usage
        .devices
        .iter()
        .filter(|device| !here.contains(&key_of(device)))
        .collect();
    if away.is_empty() {
        return;
    }
    ui.add_space(12.0);
    card(ui, &format!("Not connected now ({})", away.len()), |ui| {
        for device in away {
            let used = bytes(device.rx_bytes + device.tx_bytes);
            let seen = time_since(device.last_seen_ms);
            let label = device.name.as_deref().unwrap_or(&device.mac_address);
            fact(
                ui,
                label,
                &format!("{used} this month, last seen {seen}"),
                TEXT,
            );
        }
    });
}

fn key_of(device: &ClientTotal) -> String {
    usage_key(device.client_id, Some(&device.mac_address))
}

fn nodes(ui: &mut egui::Ui, router: &Router) {
    let configured = router.status["config"]["meshConfigs"].as_object();
    let live: Vec<_> = router
        .clients
        .iter()
        .filter(|client| !is_device(client) && client["role"] != "CONTROLLER")
        .collect();
    let gone: Vec<_> = configured
        .into_iter()
        .flatten()
        .filter(|(id, _)| !live.iter().any(|node| node["deviceId"] == id.as_str()))
        .collect();
    if live.is_empty() && gone.is_empty() {
        return;
    }
    ui.add_space(12.0);
    card(ui, "Mesh nodes", |ui| {
        for node in live {
            let label = router.node_name(node);
            let served = router
                .clients
                .iter()
                .filter(|c| is_device(c) && c["upstreamMacAddress"].is_string())
                .filter(|c| c["upstreamMacAddress"] == node["macAddress"])
                .count();
            let noun = if served == 1 { "device" } else { "devices" };
            fact(ui, label, &format!("Connected, {served} {noun}"), GOOD);
        }
        for (id, _) in gone {
            fact(
                ui,
                router.node_called(id).unwrap_or("Mesh node"),
                "Not connected",
                MUTED,
            );
        }
    });
}

fn log(ui: &mut egui::Ui, router: &Router) {
    let Some(events) = &router.events else {
        ui.label(RichText::new("Your router's log has not been read yet.").color(MUTED));
        return;
    };
    if events.is_empty() {
        ui.label(RichText::new("Your router has nothing in its log.").color(MUTED));
        return;
    }
    let mut newest_first: Vec<_> = events.iter().collect();
    newest_first.sort_by(|a, b| b.start_ms.total_cmp(&a.start_ms));
    for (idx, event) in newest_first.into_iter().enumerate() {
        if idx > 0 {
            let rect = ui.available_rect_before_wrap();
            ui.painter().hline(
                rect.x_range(),
                rect.top(),
                Stroke::new(1.0, OUTLINE.gamma_multiply(0.35)),
            );
            ui.add_space(6.0);
        }
        event_row(ui, event);
        ui.add_space(6.0);
    }
}

fn device(ui: &mut egui::Ui, router: &Router, client: &Value) {
    let key = key(client);
    card(ui, name(client), |ui| {
        let idle = number(&client["noDataIdleS"]).unwrap_or(0.0);
        let (color, state) = if client["blocked"] == true {
            (AMBER, "Paused".to_owned())
        } else if idle < IDLE_AFTER_S {
            (GOOD, "Active".into())
        } else {
            (MUTED, format!("Idle for {}", duration(idle)))
        };
        ui.horizontal(|ui| {
            status_text(ui, color, &state);
            ui.label(RichText::new(about(client)).color(MUTED));
        });
        ui.add_space(8.0);
        let text = |field: &str| first(client, &[field]).map(str::to_owned);
        let rate = |stats: &str| {
            let mbps = number(&client[stats]["rateMbps"]).filter(|mbps| *mbps > 0.0)?;
            Some(format!("{mbps:.0} Mbps"))
        };
        let through = router.clients.iter().find(|node| {
            !is_device(node)
                && node["macAddress"].is_string()
                && node["macAddress"] == client["upstreamMacAddress"]
        });
        let through = through.map(|node| match node["role"].as_str() {
            Some("CONTROLLER") => "Main router".to_owned(),
            _ => router.node_name(node).into(),
        });
        let measured = |field: &str, unit: &str| {
            let value = number(&client[field]).filter(|value| *value > 0.0)?;
            Some(format!("{value:.0} {unit}"))
        };
        let connected = number(&client["associatedTimeS"]).filter(|s| *s > 0.0);
        let both = |down: f64, up: f64| format!("{} down, {} up", bytes(down), bytes(up));
        let since_connected = || {
            let of = |stats: &str| number(&client[stats]["bytes"]);
            Some(both(of("rxStats")?, of("txStats")?))
        };
        let month = router.use_of(&key);
        let mut facts = Vec::new();
        let mut add = |label: &str, value: Option<String>, color| {
            facts.extend(value.map(|value| (label.to_owned(), value, color)));
        };
        add(
            "Name it reports",
            text("name").filter(|n| n != name(client)),
            TEXT,
        );
        add("Connected through", through, TEXT);
        add(
            "Connection",
            Some(band(client["iface"].as_str().unwrap_or("")).into()),
            TEXT,
        );
        if client["iface"] != "ETH"
            && let Some((signal, color)) = signal(client)
        {
            add("Signal", Some(signal), color);
        }
        add("Signal above noise", measured("snr", "dB"), TEXT);
        add("Channel width", measured("channelWidth", "MHz"), TEXT);
        add("Link speed, receiving", rate("rxStats"), TEXT);
        add("Link speed, sending", rate("txStats"), TEXT);
        add("IP address", text("ipAddress"), TEXT);
        add("Hardware address", text("macAddress"), TEXT);
        add("Connected for", connected.map(duration), TEXT);
        add("Used since it connected", since_connected(), TEXT);
        add(
            "Used this month",
            month.map(|month| both(month.rx_bytes, month.tx_bytes)),
            TEXT,
        );
        in_columns(ui, &facts);
        ui.add_space(4.0);
        ui.label(
            RichText::new(router.counted_since())
                .color(MUTED)
                .size(12.0),
        );
        ui.add_space(12.0);
        let speeds = router.speeds.get(&key).map_or(&[][..], Vec::as_slice);
        Chart {
            title: "Throughput while this page is open, Mbps",
            height: 200.0,
            range: Range::Quarter,
            reduce: Reduce::Mean,
            lines: &[DOWNLOAD, UPLOAD],
            events: &[],
            gap_ms: GAP_MS,
            at_least: 1.0,
            dimmed: false,
        }
        .show(ui, speeds);
    });
}

impl Router {
    /// What the user named a mesh node, by its id.
    fn node_called(&self, id: &str) -> Option<&str> {
        let named = self.status["config"]["meshConfigs"].get(id)?;
        first(named, &["displayName"])
    }

    fn node_name<'a>(&'a self, node: &'a Value) -> &'a str {
        let id = node["deviceId"].as_str();
        id.and_then(|id| self.node_called(id))
            .or_else(|| first(node, &["givenName", "name"]))
            .unwrap_or("Mesh node")
    }

    fn use_of(&self, key: &str) -> Option<&ClientTotal> {
        self.usage
            .devices
            .iter()
            .find(|device| key_of(device) == key)
    }

    /// Where the month's figures come from, and what they miss.
    fn counted_since(&self) -> String {
        match self.usage.since_ms {
            None => "Monthly use is counted by the background recorder, which has not read your \
                     router yet."
                .into(),
            Some(since) => format!(
                "Monthly use covers all traffic over your router, counted every five minutes \
                 since {}. A device that leaves and rejoins can lose a few minutes of it.",
                local(since).format("%b %-d, %H:%M")
            ),
        }
    }
}
