//! Material Design 3 dark theme tokens and shared UI components.

use crate::feed::now_ms;
use eframe::egui::{
    self, Color32, CornerRadius, Margin, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2,
};
use uplook_core::telemetry::TelemetrySample;

// Material Design 3 neutral dark tonal surface hierarchy
pub const CANVAS: Color32 = Color32::from_rgb(18, 19, 22); // Surface Dim
pub const SURFACE: Color32 = Color32::from_rgb(27, 28, 31); // Surface Container Low (cards)
pub const SURFACE_ALT: Color32 = Color32::from_rgb(33, 35, 39); // Surface Container (app bar / hover)
pub const RAISED: Color32 = Color32::from_rgb(43, 45, 50); // Surface Container High
pub const TRACK: Color32 = Color32::from_rgb(56, 59, 66); // Surface Container Highest
pub const OUTLINE: Color32 = Color32::from_rgb(66, 70, 78); // Outline Variant
pub const MUTED: Color32 = Color32::from_rgb(154, 160, 166); // On Surface Variant
pub const TEXT: Color32 = Color32::from_rgb(227, 227, 227); // On Surface

// Material Design 3 dark-mode color roles (Google Material 200/300 tones)
pub const PRIMARY: Color32 = Color32::from_rgb(168, 199, 250);
pub const ON_PRIMARY: Color32 = Color32::from_rgb(6, 46, 111);
pub const SECONDARY_CONTAINER: Color32 = Color32::from_rgb(0, 74, 119);
pub const ON_SECONDARY_CONTAINER: Color32 = Color32::from_rgb(194, 231, 255);

// Telemetry semantic colors (Material dark-mode 300 tones — legible, calm, non-neon)
pub const DOWN: Color32 = Color32::from_rgb(138, 180, 248); // Blue 300
pub const UP: Color32 = Color32::from_rgb(129, 201, 149); // Green 300
pub const AMBER: Color32 = Color32::from_rgb(253, 214, 99); // Yellow 300
pub const CRITICAL: Color32 = Color32::from_rgb(242, 139, 130); // Red 300
pub const GOOD: Color32 = UP;

const SPARK_MS: f64 = 90_000.0;

/// Configures Material Design 3 dark visuals across egui.
pub fn apply_theme(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.global_style_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(14.0, 6.0);
        style.spacing.window_margin = Margin::same(20);

        let v = &mut style.visuals;
        v.panel_fill = CANVAS;
        v.window_fill = SURFACE;
        v.window_stroke = Stroke::new(1.0, OUTLINE.gamma_multiply(0.6));
        v.window_corner_radius = CornerRadius::same(16);
        v.extreme_bg_color = CANVAS;
        v.faint_bg_color = SURFACE_ALT;
        v.override_text_color = Some(TEXT);

        v.selection.bg_fill = SECONDARY_CONTAINER;
        v.selection.stroke = Stroke::NONE;

        v.widgets.noninteractive.bg_fill = SURFACE;
        v.widgets.noninteractive.weak_bg_fill = SURFACE;
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, OUTLINE.gamma_multiply(0.5));
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        v.widgets.noninteractive.corner_radius = CornerRadius::same(12);

        v.widgets.inactive.bg_fill = SURFACE_ALT;
        v.widgets.inactive.weak_bg_fill = SURFACE_ALT;
        v.widgets.inactive.bg_stroke = Stroke::new(1.0, OUTLINE);
        v.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
        v.widgets.inactive.corner_radius = CornerRadius::same(10);

        v.widgets.hovered.bg_fill = RAISED;
        v.widgets.hovered.weak_bg_fill = RAISED;
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, OUTLINE);
        v.widgets.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        v.widgets.hovered.corner_radius = CornerRadius::same(10);
        v.widgets.hovered.expansion = 0.0;

        v.widgets.active.bg_fill = SECONDARY_CONTAINER;
        v.widgets.active.weak_bg_fill = SECONDARY_CONTAINER;
        v.widgets.active.bg_stroke = Stroke::NONE;
        v.widgets.active.fg_stroke = Stroke::new(1.0, ON_SECONDARY_CONTAINER);
        v.widgets.active.corner_radius = CornerRadius::same(10);
        v.widgets.active.expansion = 0.0;

        v.widgets.open.bg_fill = RAISED;
        v.widgets.open.weak_bg_fill = RAISED;
        v.widgets.open.bg_stroke = Stroke::new(1.0, PRIMARY);
        v.widgets.open.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        v.widgets.open.corner_radius = CornerRadius::same(10);
    });
}

/// Renders the exact app icon (`assets/icon.png`, exported from `assets/icon.svg`)
/// cropped to the squircle bounds so the top bar matches the app icon cleanly.
pub fn brand_mark(ui: &mut egui::Ui, size: f32) {
    let id = egui::Id::unique("brand_mark_tex");
    let tex = ui
        .ctx()
        .data(|d| d.get_temp::<egui::TextureHandle>(id))
        .unwrap_or_else(|| {
            let decoded = image::load_from_memory(include_bytes!("../../../assets/icon.png"))
                .expect("bundled icon.png is valid PNG");
            // Crop to the SVG squircle bounds (96..928 in 1024x1024) so it fills the top-bar slot.
            let (w, h) = (decoded.width(), decoded.height());
            let pad_x = (w * 96) / 1024;
            let pad_y = (h * 96) / 1024;
            let crop_w = w.saturating_sub(pad_x * 2).max(1);
            let crop_h = h.saturating_sub(pad_y * 2).max(1);
            let cropped = decoded.crop_imm(pad_x, pad_y, crop_w, crop_h);
            let resized = cropped.resize_exact(64, 64, image::imageops::FilterType::Lanczos3);
            let rgba = resized.to_rgba8();
            let color_image = egui::ColorImage::from_rgba_unmultiplied(
                [rgba.width() as usize, rgba.height() as usize],
                rgba.as_raw(),
            );
            let handle = ui.ctx().load_texture(
                "uplook_brand_mark",
                color_image,
                egui::TextureOptions::LINEAR,
            );
            ui.ctx().data_mut(|d| d.insert_temp(id, handle.clone()));
            handle
        });
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let rounding = CornerRadius::same((size * 188.0 / 832.0).round() as u8);
    // Subtle light rim keeps the dark icon squircle legible against the dark top bar
    // without changing the icon design itself.
    ui.painter()
        .rect_filled(rect.expand(1.0), rounding, Color32::from_rgb(46, 52, 64));
    ui.painter().image(
        tex.id(),
        rect,
        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
        Color32::WHITE,
    );
    ui.painter().rect_stroke(
        rect,
        rounding,
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(186, 202, 232, 95)),
        StrokeKind::Outside,
    );
}

/// Small crisp vector dish icon for labeling the dish picker in the top bar.
pub fn dish_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let cx = rect.center().x;
    let cy = rect.center().y;
    let w = rect.width();
    let h = rect.height();
    let stroke = Stroke::new((w * 0.11).max(1.3), color);
    // Flat panel tilted slightly upward to the right
    painter.line_segment(
        [
            Pos2::new(cx - w * 0.34, cy + h * 0.04),
            Pos2::new(cx + w * 0.32, cy + h * 0.22),
        ],
        Stroke::new((w * 0.14).max(1.8), color),
    );
    // Stem + flat base
    painter.line_segment(
        [Pos2::new(cx, cy + h * 0.14), Pos2::new(cx, cy + h * 0.40)],
        stroke,
    );
    painter.line_segment(
        [
            Pos2::new(cx - w * 0.22, cy + h * 0.40),
            Pos2::new(cx + w * 0.22, cy + h * 0.40),
        ],
        stroke,
    );
    // One clean signal arc above boresight
    let arc_pts: Vec<Pos2> = (0..=10)
        .map(|i| {
            let t = i as f32 / 10.0;
            let angle = -std::f32::consts::FRAC_PI_2 + 0.24 + (t - 0.5) * 1.15;
            Pos2::new(
                cx + angle.cos() * w * 0.34,
                cy + h * 0.12 + angle.sin() * h * 0.38,
            )
        })
        .collect();
    painter.line(
        arc_pts,
        Stroke::new((w * 0.09).max(1.1), color.gamma_multiply(0.8)),
    );
}

/// Crisp vector bell icon drawn in the top bar (no emoji).
pub fn bell_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let cx = rect.center().x;
    let w = rect.width();
    let h = rect.height();
    let stroke = Stroke::new((w * 0.095).max(1.4), color);

    // Top handle loop
    painter.circle_stroke(
        Pos2::new(cx, rect.top() + h * 0.16),
        w * 0.075,
        Stroke::new((w * 0.08).max(1.2), color),
    );

    // Bell dome + flared skirt
    let mut pts = Vec::with_capacity(17);
    pts.push(Pos2::new(rect.left() + w * 0.18, rect.top() + h * 0.74));
    pts.push(Pos2::new(rect.left() + w * 0.27, rect.top() + h * 0.56));
    pts.push(Pos2::new(rect.left() + w * 0.28, rect.top() + h * 0.42));
    for i in 0..=8 {
        let t = i as f32 / 8.0;
        let angle = std::f32::consts::PI * (1.0 - t);
        let x = cx + angle.cos() * w * 0.22;
        let y = rect.top() + h * 0.42 - angle.sin() * h * 0.20;
        pts.push(Pos2::new(x, y));
    }
    pts.push(Pos2::new(rect.left() + w * 0.72, rect.top() + h * 0.42));
    pts.push(Pos2::new(rect.left() + w * 0.73, rect.top() + h * 0.56));
    pts.push(Pos2::new(rect.left() + w * 0.82, rect.top() + h * 0.74));
    painter.line(pts, stroke);

    // Rim bar
    painter.line_segment(
        [
            Pos2::new(rect.left() + w * 0.14, rect.top() + h * 0.74),
            Pos2::new(rect.left() + w * 0.86, rect.top() + h * 0.74),
        ],
        stroke,
    );

    // Clapper arc/dot
    painter.circle_filled(
        Pos2::new(cx, rect.top() + h * 0.85),
        (w * 0.085).max(1.4),
        color,
    );
}

/// Crisp vector warning triangle icon (no emoji).
pub fn warning_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let cx = rect.center().x;
    let top = Pos2::new(cx, rect.top() + rect.height() * 0.12);
    let left = Pos2::new(
        rect.left() + rect.width() * 0.10,
        rect.bottom() - rect.height() * 0.14,
    );
    let right = Pos2::new(
        rect.right() - rect.width() * 0.10,
        rect.bottom() - rect.height() * 0.14,
    );
    let stroke = Stroke::new((rect.width() * 0.095).max(1.4), color);
    painter.line(vec![top, right, left, top], stroke);
    painter.line_segment(
        [
            Pos2::new(cx, rect.top() + rect.height() * 0.40),
            Pos2::new(cx, rect.top() + rect.height() * 0.64),
        ],
        stroke,
    );
    painter.circle_filled(
        Pos2::new(cx, rect.top() + rect.height() * 0.76),
        (rect.width() * 0.065).max(1.2),
        color,
    );
}

/// Crisp vector refresh icon (circular arrow arc, no emoji).
pub fn refresh_icon(painter: &egui::Painter, rect: Rect, color: Color32) {
    let center = rect.center();
    let r = rect.width().min(rect.height()) * 0.36;
    let stroke = Stroke::new(1.7, color);
    let start = -0.35_f32;
    let span = std::f32::consts::PI * 1.55;
    let pts: Vec<Pos2> = (0..=18)
        .map(|i| {
            let a = start + span * (i as f32 / 18.0);
            Pos2::new(center.x + a.cos() * r, center.y + a.sin() * r)
        })
        .collect();
    painter.line(pts, stroke);
    let end_a = start + span;
    let tip = Pos2::new(center.x + end_a.cos() * r, center.y + end_a.sin() * r);
    // Tangent pointing along arc motion (clockwise in screen coords).
    let tx = -end_a.sin();
    let ty = end_a.cos();
    let nx = end_a.cos();
    let ny = end_a.sin();
    let back = Pos2::new(tip.x - tx * 4.2, tip.y - ty * 4.2);
    painter.line_segment(
        [tip, Pos2::new(back.x + nx * 3.0, back.y + ny * 3.0)],
        stroke,
    );
    painter.line_segment(
        [tip, Pos2::new(back.x - nx * 3.0, back.y - ny * 3.0)],
        stroke,
    );
}

/// Compact vector Refresh icon button with tooltip and keyboard focus ring.
pub fn refresh_button(ui: &mut egui::Ui) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
    let response = response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Refresh");
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Refresh"));
    let p = ui.painter();
    if response.hovered() {
        p.rect_filled(rect, CornerRadius::same(99), RAISED);
    }
    if response.has_focus() {
        p.rect_stroke(
            rect,
            CornerRadius::same(99),
            Stroke::new(1.5, PRIMARY),
            StrokeKind::Inside,
        );
    }
    let color = if response.hovered() { TEXT } else { MUTED };
    refresh_icon(p, rect, color);
    response
}

/// Plain-language signal quality rating.
pub fn signal_quality_label(q: Option<f64>) -> (&'static str, Color32) {
    match q {
        None => ("Unavailable", MUTED),
        Some(v) if v >= 0.85 => ("Excellent", GOOD),
        Some(v) if v >= 0.65 => ("Good", GOOD),
        Some(v) if v >= 0.40 => ("Fair", AMBER),
        Some(_) => ("Weak", CRITICAL),
    }
}

/// Calm inline Sample data label shown on every page while signed out.
pub fn sample_data_note(ui: &mut egui::Ui) {
    egui::Frame::new()
        .fill(AMBER.gamma_multiply(0.10))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                dot(ui, AMBER);
                ui.label(
                    RichText::new("Sample data — sign in from the top bar to see your own dish.")
                        .color(TEXT)
                        .size(12.5),
                );
            });
        });
}

/// Simple solid status dot (no neon halo).
pub fn dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(7.0, 7.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 3.2, color);
}

/// Clean inline status indicator: solid dot + plain text.
pub fn status_text(ui: &mut egui::Ui, color: Color32, text: &str) -> egui::Response {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        if ui.layout().main_dir() == egui::Direction::RightToLeft {
            ui.label(RichText::new(text).color(color).size(12.5));
            dot(ui, color);
        } else {
            dot(ui, color);
            ui.add(egui::Label::new(RichText::new(text).color(color).size(12.5)).wrap());
        }
    })
    .response
}

/// Material 3 tonal chip/badge (no border).
pub fn chip(ui: &mut egui::Ui, color: Color32, text: &str) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.16))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(color).size(11.5));
        });
}

/// Material 3 navigation pill tab.
pub fn nav_tab(ui: &mut egui::Ui, selected: bool, label: &str) -> egui::Response {
    let (fill, color) = if selected {
        (SECONDARY_CONTAINER, ON_SECONDARY_CONTAINER)
    } else {
        (Color32::TRANSPARENT, MUTED)
    };
    let resp = ui
        .add(
            egui::Button::new(RichText::new(label).size(13.0).color(color))
                .fill(fill)
                .stroke(Stroke::NONE)
                .corner_radius(CornerRadius::same(99)),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.has_focus() {
        ui.painter()
            .rect_stroke(resp.rect, 99, Stroke::new(1.5, PRIMARY), StrokeKind::Inside);
    }
    resp
}

/// Material 3 filled primary button.
pub fn primary_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(label).size(12.5).strong().color(ON_PRIMARY))
            .fill(PRIMARY)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(99)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Material 3 outlined secondary button.
pub fn outlined_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(label).size(12.5).color(PRIMARY))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0, OUTLINE))
            .corner_radius(CornerRadius::same(99)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Material 3 text button for subtle utility actions (e.g. Reset view).
pub fn text_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(label).size(12.0).color(PRIMARY))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(99)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Material 3 outlined segmented button group that hugs its items cleanly.
pub fn segmented_control<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    current: &mut T,
    options: &[(T, &str)],
) {
    let rtl = ui.layout().main_dir() == egui::Direction::RightToLeft;
    egui::Frame::new()
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::new(1.0, OUTLINE))
        .corner_radius(CornerRadius::same(99))
        .inner_margin(Margin::same(2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let mut draw = |&(value, label): &(T, &str)| {
                    let selected = *current == value;
                    let (fill, color) = if selected {
                        (SECONDARY_CONTAINER, ON_SECONDARY_CONTAINER)
                    } else {
                        (Color32::TRANSPARENT, MUTED)
                    };
                    let btn = egui::Button::new(RichText::new(label).size(12.0).color(color))
                        .fill(fill)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(99));
                    if ui
                        .add(btn)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        *current = value;
                    }
                };
                if rtl {
                    for opt in options.iter().rev() {
                        draw(opt);
                    }
                } else {
                    for opt in options {
                        draw(opt);
                    }
                }
            });
        });
}

/// A clean Material 3 slider with a circular thumb and filled active track.
pub fn m3_slider(ui: &mut egui::Ui, value: &mut usize, max: usize, width: f32) -> egui::Response {
    let height = 22.0;
    let (rect, mut response) =
        ui.allocate_exact_size(egui::vec2(width.max(80.0), height), Sense::click_and_drag());
    let thumb_r = 7.0;
    let track_left = rect.left() + thumb_r;
    let track_right = rect.right() - thumb_r;
    let track_w = (track_right - track_left).max(1.0);

    if (response.clicked() || response.dragged())
        && let Some(pos) = response.interact_pointer_pos()
    {
        let t = ((pos.x - track_left) / track_w).clamp(0.0, 1.0);
        let next = (t * max as f32).round() as usize;
        if next != *value {
            *value = next;
            response.mark_changed();
        }
    }

    let frac = if max == 0 {
        1.0
    } else {
        (*value as f32 / max as f32).clamp(0.0, 1.0)
    };
    let thumb_x = track_left + track_w * frac;
    let cy = rect.center().y;
    let p = ui.painter();

    // Inactive track
    let track_rect = Rect::from_min_max(
        Pos2::new(track_left, cy - 2.0),
        Pos2::new(track_right, cy + 2.0),
    );
    p.rect_filled(track_rect, 2.0, TRACK);

    // Active track
    let active_rect = Rect::from_min_max(
        Pos2::new(track_left, cy - 2.0),
        Pos2::new(thumb_x, cy + 2.0),
    );
    p.rect_filled(active_rect, 2.0, PRIMARY);

    // Subtle state layer on hover/drag
    if response.hovered() || response.dragged() {
        p.circle_filled(Pos2::new(thumb_x, cy), 12.0, PRIMARY.gamma_multiply(0.16));
    }
    // Crisp circular thumb
    p.circle_filled(Pos2::new(thumb_x, cy), thumb_r, PRIMARY);

    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Material 3 tonal card (elevated by surface tone, no heavy border).
pub fn card<R>(ui: &mut egui::Ui, title: &str, content: impl FnOnce(&mut egui::Ui) -> R) -> R {
    card_header(ui, title, |_| {}, content)
}

/// Material 3 tonal card with a title on the left and optional right-aligned header controls.
pub fn card_header<R>(
    ui: &mut egui::Ui,
    title: &str,
    right: impl FnOnce(&mut egui::Ui),
    content: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    egui::Frame::new()
        .fill(SURFACE)
        .corner_radius(CornerRadius::same(16))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).size(15.0).strong().color(TEXT));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // Use an inner left-to-right container so controls stay in natural order
                    // and hug their content cleanly against the right edge.
                    ui.horizontal(|ui| right(ui));
                });
            });
            ui.add_space(10.0);
            content(ui)
        })
        .inner
}

/// A label with its value at the far edge and a subtle Material divider.
pub fn fact(ui: &mut egui::Ui, label: &str, value: &str, color: Color32) {
    let row = ui
        .horizontal(|ui| {
            ui.label(RichText::new(label).color(MUTED).size(13.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(value).color(color).size(13.0)).truncate());
            });
        })
        .response;
    ui.painter().hline(
        row.rect.x_range(),
        row.rect.bottom() + 4.0,
        Stroke::new(1.0, OUTLINE.gamma_multiply(0.35)),
    );
    ui.add_space(4.0);
}

/// A compact Material tonal readout box for summary strips and modals.
pub fn kpi_box(ui: &mut egui::Ui, label: &str, value: &str, color: Color32) {
    egui::Frame::new()
        .fill(SURFACE_ALT)
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(label).color(MUTED).size(11.5));
            ui.add_space(2.0);
            ui.label(RichText::new(value).size(20.0).strong().color(color));
        });
}

/// One reading of the dish, and how to show it.
#[derive(Clone, Copy)]
pub struct Metric {
    pub name: &'static str,
    pub unit: &'static str,
    pub digits: usize,
    pub color: Color32,
    pub of: fn(&TelemetrySample) -> Option<f64>,
}

/// Material 3 tonal KPI card with clean sparkline.
pub fn tile(
    ui: &mut egui::Ui,
    metric: &Metric,
    value: Option<f64>,
    samples: &[TelemetrySample],
    dimmed: bool,
) -> egui::Response {
    let digits = metric.digits;
    let id = ui.scope_id().with(("tile", metric.name));
    let hovered = ui.ctx().pointer_hover_pos().is_some_and(|pos| {
        ui.ctx()
            .data(|d| d.get_temp::<Rect>(id))
            .is_some_and(|rect| rect.contains(pos))
    });

    let fill = if hovered { SURFACE_ALT } else { SURFACE };
    let val_color = if dimmed {
        TEXT.gamma_multiply(0.45)
    } else {
        TEXT
    };
    let label_color = if dimmed {
        MUTED.gamma_multiply(0.65)
    } else {
        MUTED
    };

    let shown = egui::Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(16))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(metric.name).color(label_color).size(12.0));
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                let text = value.map_or("—".into(), |v| format!("{v:.digits$}"));
                ui.label(RichText::new(text).size(24.0).strong().color(val_color));
                ui.label(RichText::new(metric.unit).color(label_color).size(12.5));
            });
            ui.add_space(4.0);
            if metric.name == "Obstructed" {
                obstruction_bar(ui, value, dimmed);
            } else {
                sparkline(ui, metric, samples, dimmed);
            }
        });

    let rect = shown.response.rect;
    ui.ctx().data_mut(|d| d.insert_temp(id, rect));
    let response = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.has_focus() {
        ui.painter()
            .rect_stroke(rect, 16, Stroke::new(1.5, PRIMARY), StrokeKind::Inside);
    }
    response
}

fn obstruction_bar(ui: &mut egui::Ui, percent: Option<f64>, dimmed: bool) {
    let size = egui::vec2(ui.available_width(), 24.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let Some(pct) = percent else {
        return;
    };
    let (mut color, caption) = match pct {
        ..0.5 => (GOOD, "Clear sky"),
        ..3.0 => (AMBER, "Minor"),
        _ => (CRITICAL, "Obstructed"),
    };
    if dimmed {
        color = MUTED.gamma_multiply(0.5);
    }
    let bar_rect = Rect::from_min_size(
        Pos2::new(rect.left(), rect.top() + 3.0),
        egui::vec2(rect.width(), 4.0),
    );
    ui.painter().rect_filled(bar_rect, 2.0, TRACK);
    let fill_frac = ((pct / 10.0) as f32).clamp(0.03, 1.0);
    let filled = Rect::from_min_size(
        bar_rect.min,
        egui::vec2(bar_rect.width() * fill_frac, bar_rect.height()),
    );
    ui.painter().rect_filled(filled, 2.0, color);
    ui.painter().text(
        Pos2::new(rect.left(), rect.bottom() - 1.0),
        egui::Align2::LEFT_BOTTOM,
        if dimmed { "Last reading" } else { caption },
        egui::FontId::proportional(11.0),
        if dimmed {
            MUTED.gamma_multiply(0.6)
        } else {
            MUTED
        },
    );
}

fn sparkline(ui: &mut egui::Ui, metric: &Metric, samples: &[TelemetrySample], dimmed: bool) {
    let size = egui::vec2(ui.available_width(), 24.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let Some(newest) = samples.last().map(|s| s.timestamp_ms) else {
        return;
    };
    let from = newest - SPARK_MS;
    let shown = &samples[samples.partition_point(|s| s.timestamp_ms < from)..];
    let values = || shown.iter().filter_map(metric.of);
    let (low, high) = values().fold((f64::MAX, f64::MIN), |(low, high), value| {
        (low.min(value), high.max(value))
    });
    if low > high {
        return;
    }
    let line_color = if dimmed {
        metric.color.gamma_multiply(0.35)
    } else {
        metric.color
    };
    // A steady reading is drawn through the middle, not along an edge.
    let span = (high - low).max(1e-6);
    let place = |sample: &TelemetrySample| {
        let val = (metric.of)(sample)?;
        let up = if high - low < 1e-6 {
            0.5
        } else {
            (val - low) / span
        };
        Some(egui::pos2(
            rect.left() + rect.width() * ((sample.timestamp_ms - from) / SPARK_MS) as f32,
            rect.bottom() - 2.0 - (rect.height() - 4.0) * up as f32,
        ))
    };

    let mut segment: Vec<Pos2> = Vec::new();
    let flush = |ui: &egui::Ui, pts: &mut Vec<Pos2>| {
        if pts.len() >= 2 {
            ui.painter().line(pts.clone(), Stroke::new(1.5, line_color));
        }
        pts.clear();
    };

    for sample in shown {
        if let Some(pt) = place(sample) {
            segment.push(pt);
        } else {
            flush(ui, &mut segment);
        }
    }
    flush(ui, &mut segment);
}

pub fn time_since(at_ms: f64) -> String {
    let seconds = ((now_ms() - at_ms) / 1000.0).max(0.0);
    match seconds {
        ..60.0 => "just now".into(),
        ..7200.0 => format!("{:.0} min ago", (seconds / 60.0).floor()),
        ..172_800.0 => format!("{:.0} h ago", (seconds / 3600.0).floor()),
        _ => format!("{:.0} days ago", (seconds / 86_400.0).floor()),
    }
}

/// The two largest units, as in "1d 0h", "11h 27m" or "4m 31s".
pub fn duration(seconds: f64) -> String {
    let whole = seconds.max(0.0) as u64;
    let (days, hours, minutes) = (whole / 86_400, whole / 3600 % 24, whole / 60 % 60);
    match (days, hours, minutes) {
        (0, 0, 0) if seconds < 10.0 => format!("{seconds:.1}s"),
        (0, 0, 0) => format!("{whole}s"),
        (0, 0, _) => format!("{minutes}m {}s", whole % 60),
        (0, _, _) => format!("{hours}h {minutes}m"),
        _ => format!("{days}d {hours}h"),
    }
}
