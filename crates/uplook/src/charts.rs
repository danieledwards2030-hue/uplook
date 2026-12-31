//! Time charts of the dish's readings.

use crate::look::{Metric, critical, dot, muted, outline, segmented_control, text};
use eframe::egui::{self, Color32, RichText};
use egui_plot::{
    AxisHints, Bar, BarChart, GridInput, GridMark, Line, Plot, PlotPoints, Span,
    uniform_grid_spacer,
};
use uplook_core::telemetry::{EventKind, OutageEvent, TelemetrySample, outage_event_kind};

/// About as many as a chart is wide. More would only overlap.
const MOST_POINTS: f64 = 720.0;
/// Seconds without a reading that make a gap, not jitter.
pub const GAP_MS: f64 = 5_000.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Range {
    Quarter,
    Hour,
    SixHours,
}

impl Range {
    const ALL: [(Self, &str); 3] = [
        (Self::Quarter, "15 min"),
        (Self::Hour, "1 hour"),
        (Self::SixHours, "6 hours"),
    ];

    fn minutes(self) -> f64 {
        match self {
            Self::Quarter => 15.0,
            Self::Hour => 60.0,
            Self::SixHours => 360.0,
        }
    }

    /// The axis counts minutes, or hours where there are many.
    fn axis(self) -> (f64, &'static str) {
        match self {
            Self::SixHours => (3_600_000.0, "h"),
            _ => (60_000.0, "min"),
        }
    }

    pub fn within(self, samples: &[TelemetrySample]) -> &[TelemetrySample] {
        let newest = samples.last().map_or(0.0, |s| s.timestamp_ms);
        let from = newest - self.minutes() * 60_000.0;
        &samples[samples.partition_point(|s| s.timestamp_ms < from)..]
    }

    pub fn pick(&mut self, ui: &mut egui::Ui) {
        segmented_control(ui, self, &Self::ALL);
    }
}

/// How the seconds under one point become one value.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Reduce {
    Mean,
    /// Keeps spikes, which an average would hide.
    Max,
}

fn reduced(
    samples: &[TelemetrySample],
    metric: &Metric,
    bucket_ms: f64,
    reduce: Reduce,
    gap_ms: f64,
) -> Vec<(f64, f64)> {
    // Cut on the clock, so points hold still as time goes on.
    let groups = samples.chunk_by(|a, b| {
        (a.timestamp_ms / bucket_ms).floor() == (b.timestamp_ms / bucket_ms).floor()
    });
    let mut points: Vec<(f64, f64)> = Vec::new();
    let mut last_ms = f64::NAN;
    for group in groups {
        let at = group[group.len() / 2].timestamp_ms;
        // Nothing recorded, or no reading, breaks the line.
        if group[0].timestamp_ms - last_ms > gap_ms {
            points.push((at, f64::NAN));
        }
        last_ms = group[group.len() - 1].timestamp_ms;
        let values = group.iter().filter_map(metric.of);
        let (count, sum, most) = values.fold((0.0, 0.0, f64::MIN), |(n, sum, most), value| {
            (n + 1.0, sum + value, value.max(most))
        });
        let value = match reduce {
            _ if count == 0.0 => f64::NAN,
            Reduce::Mean => sum / count,
            Reduce::Max => most,
        };
        points.push((at, value));
    }
    points
}

pub struct Chart<'a> {
    pub title: &'a str,
    pub height: f32,
    pub range: Range,
    pub reduce: Reduce,
    pub lines: &'a [Metric],
    /// Drawn as red bands where given.
    pub events: &'a [OutageEvent],
    /// Longer than this between readings breaks the line.
    pub gap_ms: f64,
    /// The axis reaches this high even when no reading does.
    pub at_least: f64,
    /// Draws stale readings dimmed (offline / quiet / expired).
    pub dimmed: bool,
}

/// Picks a clean round Y-axis ceiling and tick marks so there is always at least
/// one round label strictly above 0, without overlapping even on compact Home charts.
fn nice_y_scale(max_y: f64, height: f32) -> (f64, Vec<GridMark>) {
    let target = if max_y > 0.0 { max_y } else { 1.0 };
    let rough = target / 2.0;
    let power = 10f64.powf(rough.log10().floor());
    let step = [1.0, 2.0, 5.0, 10.0]
        .into_iter()
        .map(|n| n * power)
        .find(|&s| (target / s).ceil() <= 2.0)
        .unwrap_or(10.0 * power);
    let top = (target / step).ceil().max(1.0) * step;
    let show_mid = (top - 2.0 * step).abs() < step * 0.01 && height >= 64.0;
    let spacing = if show_mid { step } else { top };
    let mut marks = vec![GridMark {
        value: 0.0,
        step_size: spacing,
    }];
    if show_mid {
        marks.push(GridMark {
            value: step,
            step_size: spacing,
        });
    }
    marks.push(GridMark {
        value: top,
        step_size: spacing,
    });
    (top, marks)
}

impl Chart<'_> {
    pub fn show(&self, ui: &mut egui::Ui, samples: &[TelemetrySample]) {
        let shown = self.range.within(samples);
        let now = shown.last().map_or(0.0, |s| s.timestamp_ms);
        let (unit_ms, unit) = self.range.axis();
        let across = self.range.minutes() * 60_000.0 / unit_ms;
        let bucket_ms = (self.range.minutes() * 60_000.0 / MOST_POINTS).max(1000.0);
        let all_series: Vec<Vec<(f64, f64)>> = self
            .lines
            .iter()
            .map(|line| reduced(shown, line, bucket_ms, self.reduce, self.gap_ms))
            .collect();
        let max_y = all_series
            .iter()
            .flatten()
            .map(|(_, v)| *v)
            .filter(|v| v.is_finite())
            .fold(0.0_f64, f64::max)
            .max(self.at_least);
        let (y_top, y_marks) = nice_y_scale(max_y, self.height);
        let title_color = if self.dimmed {
            text().gamma_multiply(0.6)
        } else {
            text()
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(self.title).color(title_color).size(12.5));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                for line in self.lines.iter().rev() {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        let c = if self.dimmed {
                            (line.color)().gamma_multiply(0.4)
                        } else {
                            (line.color)()
                        };
                        dot(ui, c);
                        ui.label(RichText::new(line.name).color(muted()).size(11.5));
                    });
                }
            });
        });
        ui.scope(|ui| {
            ui.visuals_mut().widgets.noninteractive.bg_stroke.color = outline();
            ui.visuals_mut().widgets.noninteractive.fg_stroke.color = muted();
            let y_axis = AxisHints::new_y()
                .formatter(|mark, _| plain(mark.value))
                .min_thickness(32.0)
                .label_spacing(egui::Rangef::new(14.0, 20.0));
            Plot::new(self.title.to_owned())
                .height(self.height)
                .y_axis_min_width(32.0)
                .custom_y_axes(vec![y_axis])
                .grid_spacing(egui::Rangef::new(10.0, 20.0))
                .grid_color(Color32::from_rgba_unmultiplied(154, 160, 166, 36))
                .allow_drag(false)
                .allow_zoom(false)
                .allow_scroll(false)
                .allow_boxed_zoom(false)
                .include_x(-across)
                .include_x(0.0)
                .include_y(0.0)
                .include_y(y_top)
                .show_background(false)
                .y_grid_spacer(move |_| y_marks.clone())
                .x_grid_spacer(uniform_grid_spacer(move |_| {
                    let step = match across {
                        a if a <= 8.0 => 2.0,
                        a if a <= 20.0 => 5.0,
                        _ => 15.0,
                    };
                    [step, step * 2.0, step * 4.0]
                }))
                .x_axis_formatter(move |mark, _| match mark.value {
                    v if v > -0.01 => "now".into(),
                    v => format!("{v:.0} {unit}"),
                })
                .show(ui, |plot| {
                    let x = |at_ms: f64| (at_ms - now) / unit_ms;
                    let outages = self.events.iter().filter(|event| {
                        outage_event_kind(&event.cause) == EventKind::Outage
                            && x(event.start_ms + event.duration_ms) > -across
                            && x(event.start_ms) < 0.0
                    });
                    for outage in outages {
                        let from = x(outage.start_ms).max(-across);
                        // A brief one is still worth a visible mark.
                        let to = x(outage.start_ms + outage.duration_ms).max(from + across / 300.0);
                        plot.span(
                            Span::new("", from..=to.min(0.0).max(from))
                                .fill(critical().gamma_multiply(if self.dimmed {
                                    0.12
                                } else {
                                    0.28
                                }))
                                .border_width(0.0),
                        );
                    }
                    for (line, pts) in self.lines.iter().zip(all_series) {
                        let col = if self.dimmed {
                            (line.color)().gamma_multiply(0.38)
                        } else {
                            (line.color)()
                        };
                        let mut named = false;
                        for run in pts.split(|(_, value)| !value.is_finite()) {
                            if run.is_empty() {
                                continue;
                            }
                            let points: PlotPoints =
                                run.iter().map(|&(at, value)| [x(at), value]).collect();
                            let label = if !named {
                                named = true;
                                line.name
                            } else {
                                ""
                            };
                            plot.line(
                                Line::new(label, points)
                                    .color(col)
                                    .width(1.7)
                                    .fill(0.0)
                                    .fill_alpha(if self.dimmed { 0.02 } else { 0.06 }),
                            );
                        }
                    }
                });
        });
    }
}

/// One series inside a shared `bar_chart`.
pub struct BarSeries<'a> {
    pub label: &'a str,
    pub color: Color32,
    pub values: &'a [Option<f64>],
}

/// Optional vertical dashed marker placed at a bar index (e.g. a firmware update).
#[derive(Debug, Clone)]
pub struct ChartMarker {
    pub index: usize,
    pub label: String,
}

/// Shared bar chart used by both Plan and History.
///
/// Leaves clean vertical headroom above the tallest bar and displays hover tooltips in
/// egui's floating tooltip layer (clamped inside the window viewport), so date and value
/// labels are never clipped for the tallest, first, or last bars — even at 720×520.
#[allow(clippy::too_many_arguments)]
pub fn bar_chart(
    ui: &mut egui::Ui,
    id: impl egui::AsIdSalt,
    height: f32,
    y_axis_label: Option<&str>,
    x_label: impl Fn(usize) -> String,
    format_value: impl Fn(f64) -> String,
    series: &[BarSeries<'_>],
) {
    bar_chart_with_markers(
        ui,
        id,
        height,
        y_axis_label,
        x_label,
        format_value,
        series,
        &[],
    );
}

#[allow(clippy::too_many_arguments)]
pub fn bar_chart_with_markers(
    ui: &mut egui::Ui,
    id: impl egui::AsIdSalt,
    height: f32,
    y_axis_label: Option<&str>,
    x_label: impl Fn(usize) -> String,
    format_value: impl Fn(f64) -> String,
    series: &[BarSeries<'_>],
    markers: &[ChartMarker],
) {
    let Some(first) = series.first() else {
        return;
    };
    let count = first.values.len();
    if count == 0 {
        return;
    }

    if series.len() > 1 {
        ui.horizontal(|ui| {
            for s in series {
                dot(ui, s.color);
                ui.label(RichText::new(s.label).color(muted()).size(12.0));
                ui.add_space(6.0);
            }
        });
        ui.add_space(4.0);
    }

    let max_val = series
        .iter()
        .flat_map(|s| s.values.iter().copied().flatten())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .fold(0.0_f64, f64::max);
    let y_top = if max_val > 0.0 { max_val * 1.18 } else { 1.0 };

    let (x_min, x_max) = if count == 1 {
        (-0.6, 0.6)
    } else {
        (-0.5, count as f64 - 0.5)
    };

    let width = (0.76 / series.len() as f64).min(0.68);
    let charts: Vec<_> = series
        .iter()
        .enumerate()
        .map(|(which, s)| {
            let shift = (which as f64 - (series.len() - 1) as f64 / 2.0) * width;
            let bars = s.values.iter().enumerate().filter_map(|(at, value)| {
                let v = (*value)?;
                if !v.is_finite() {
                    return None;
                }
                Some(Bar::new(at as f64 + shift, v.max(0.0)).width(width * 0.88))
            });
            BarChart::new(s.label.to_owned(), bars.collect())
                .color(s.color)
                // Suppress egui_plot's built-in clipped element text; we render a floating
                // egui tooltip below instead.
                .element_formatter(Box::new(|_, _| String::new()))
        })
        .collect();

    let x_axis_labels: Vec<String> = (0..count).map(&x_label).collect();
    let labels_for_axis = x_axis_labels.clone();

    let plot_resp = ui
        .scope(|ui| {
            ui.visuals_mut().widgets.noninteractive.bg_stroke.color = outline();
            ui.visuals_mut().widgets.noninteractive.fg_stroke.color = muted();
            let mut plot = Plot::new(id)
                .height(height)
                .allow_drag(false)
                .allow_zoom(false)
                .allow_scroll(false)
                .allow_boxed_zoom(false)
                .show_x(false)
                .show_y(false)
                .show_background(false)
                .show_grid([false, true])
                .include_x(x_min)
                .include_x(x_max)
                .include_y(0.0)
                .include_y(y_top)
                .y_grid_spacer(round_steps())
                .y_axis_formatter(|mark, _| plain(mark.value))
                .x_axis_formatter(move |mark, _| {
                    let place = mark.value.round();
                    if (mark.value - place).abs() > 0.01 || place < 0.0 {
                        return String::new();
                    }
                    labels_for_axis
                        .get(place as usize)
                        .cloned()
                        .unwrap_or_default()
                });
            if let Some(y_label) = y_axis_label {
                plot = plot.y_axis_label(y_label);
            }
            plot.show(ui, |plot| {
                for chart in charts {
                    plot.bar_chart(chart);
                }
                for m in markers {
                    plot.vline(
                        egui_plot::VLine::new("", m.index as f64)
                            .color(crate::look::primary().gamma_multiply(0.75))
                            .width(1.4)
                            .style(egui_plot::LineStyle::Dashed { length: 5.0 }),
                    );
                }
            })
        })
        .inner;

    let hovered_slot = if let Some(pointer) = plot_resp.response.hover_pos()
        && plot_resp.response.rect.contains(pointer)
    {
        let coord = plot_resp.transform.value_from_position(pointer);
        let idx_f = coord.x.round();
        if idx_f >= 0.0 && (idx_f as usize) < count && (coord.x - idx_f).abs() <= 0.5 {
            Some((idx_f as usize, egui::PopupAnchor::Pointer))
        } else {
            None
        }
    } else {
        None
    };

    if let Some((idx, anchor)) = hovered_slot {
        let slot_label = &x_axis_labels[idx];
        let has_marker = markers.iter().any(|m| m.index == idx);
        let has_any = has_marker
            || series
                .iter()
                .any(|s| s.values.get(idx).and_then(|v| *v).is_some());
        if has_any {
            egui::Tooltip::always_open(
                ui.ctx().clone(),
                plot_resp.response.layer_id,
                plot_resp.response.id.with(("bar_tip", idx)),
                anchor,
            )
            .show(|ui| {
                if !slot_label.is_empty() {
                    ui.label(RichText::new(slot_label).strong().color(text()).size(12.0));
                }
                for s in series {
                    if let Some(Some(val)) = s.values.get(idx) {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            dot(ui, s.color);
                            let line = if series.len() > 1 {
                                format!("{}: {}", s.label, format_value(*val))
                            } else {
                                format_value(*val)
                            };
                            ui.label(RichText::new(line).color(text()).size(12.0));
                        });
                    }
                }
                for m in markers.iter().filter(|m| m.index == idx) {
                    ui.label(
                        RichText::new(&m.label)
                            .color(crate::look::primary())
                            .size(11.5),
                    );
                }
            });
        }
    }
}

/// Round steps, about four to the chart, so that every line is worth a label.
pub fn round_steps() -> impl Fn(GridInput) -> Vec<GridMark> {
    uniform_grid_spacer(|input| {
        let rough = (input.bounds.1 - input.bounds.0).max(1e-6) / 4.0;
        let power = 10f64.powf(rough.log10().floor());
        let steps = [1.0, 2.0, 5.0, 10.0].map(|n| n * power);
        let step = steps.into_iter().find(|s| *s >= rough).unwrap_or(rough);
        [step, step * 10.0, step * 100.0]
    })
}

/// Without the noise of binary fractions.
pub fn plain(value: f64) -> String {
    format!("{}", (value * 1e4).round() / 1e4)
}
