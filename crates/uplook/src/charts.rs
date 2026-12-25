//! Time charts of the dish's readings.

use crate::look::{CRITICAL, MUTED, Metric, TEXT, dot, segmented_control};
use eframe::egui::{self, Color32, RichText};
use egui_plot::{GridInput, GridMark, Line, Plot, PlotPoints, Span, uniform_grid_spacer};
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
}

impl Chart<'_> {
    pub fn show(&self, ui: &mut egui::Ui, samples: &[TelemetrySample]) {
        let shown = self.range.within(samples);
        let now = shown.last().map_or(0.0, |s| s.timestamp_ms);
        let (unit_ms, unit) = self.range.axis();
        let across = self.range.minutes() * 60_000.0 / unit_ms;
        let bucket_ms = (self.range.minutes() * 60_000.0 / MOST_POINTS).max(1000.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(self.title).color(TEXT).size(12.5));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                for line in self.lines.iter().rev() {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        dot(ui, line.color);
                        ui.label(RichText::new(line.name).color(MUTED).size(11.5));
                    });
                }
            });
        });
        ui.scope(|ui| {
            ui.visuals_mut().widgets.noninteractive.bg_stroke.color = Color32::from_rgb(44, 46, 52);
            ui.visuals_mut().widgets.noninteractive.fg_stroke.color = MUTED;
            Plot::new(self.title.to_owned())
                .height(self.height)
                .allow_drag(false)
                .allow_zoom(false)
                .allow_scroll(false)
                .allow_boxed_zoom(false)
                .include_x(-across)
                .include_x(0.0)
                .include_y(0.0)
                .include_y(self.at_least)
                .show_background(false)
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
                                .fill(CRITICAL.gamma_multiply(0.28))
                                .border_width(0.0),
                        );
                    }
                    for line in self.lines {
                        let points: PlotPoints =
                            reduced(shown, line, bucket_ms, self.reduce, self.gap_ms)
                                .into_iter()
                                .map(|(at, value)| [x(at), value])
                                .collect();
                        plot.line(
                            Line::new(line.name, points)
                                .color(line.color)
                                .width(1.7)
                                .fill(0.0)
                                .fill_alpha(0.06),
                        );
                    }
                });
        });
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
