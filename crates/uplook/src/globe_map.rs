//! The map on the Satellites globe: land, lakes, borders and place names.
//!
//! Everything is bundled (Natural Earth, public domain, built by `tools/build-map.py`),
//! so no map service is ever contacted.

use crate::look::{muted, outline};
use eframe::egui::{
    Align2, Color32, FontId, Mesh, Painter, Pos2, Rect, Shape, Stroke, Vec2, epaint::Vertex, vec2,
};
use std::sync::LazyLock;

const OCEAN: Color32 = Color32::from_rgb(14, 24, 40);
const LAND: Color32 = Color32::from_rgb(38, 56, 62);
const COAST: Color32 = Color32::from_rgb(150, 182, 196);
const BORDER: Color32 = Color32::from_rgb(120, 140, 156);
const PLACE: Color32 = Color32::from_rgb(222, 228, 236);

/// The detailed map is used once the globe is this many times its full size.
const DETAIL_ZOOM: f32 = 2.2;
/// City names begin at this web map zoom level. A whole globe is about 2.3.
const CITIES_FROM: f32 = 3.3;
const MOST_NAMES: usize = 70;

type Unit = [f32; 3];

/// Points on the unit sphere and a bound around them, so far ones are skipped at once.
struct Piece {
    points: Vec<Unit>,
    middle: Unit,
    reach: f32,
}

struct Level {
    land: Vec<(Piece, Vec<u16>)>,
    lines: Vec<(u16, Piece)>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Country,
    State,
    City,
}

struct Place {
    kind: Kind,
    from: f32,
    at: Unit,
    name: &'static str,
}

static LEVELS: LazyLock<[Level; 2]> = LazyLock::new(|| {
    let mut r = Reader(include_bytes!("../../../assets/map/globe.bin"));
    [r.level(), r.level()]
});

static PLACES: LazyLock<Vec<Place>> = LazyLock::new(|| {
    let mut places: Vec<Place> = include_str!("../../../assets/map/labels.tsv")
        .lines()
        .filter_map(|line| {
            let mut part = line.split('\t');
            let kind = match part.next()? {
                "n" => Kind::Country,
                "s" => Kind::State,
                _ => Kind::City,
            };
            let from = part.next()?.parse().ok()?;
            let lon = part.next()?.parse().ok()?;
            let lat = part.next()?.parse().ok()?;
            let name = part.next()?;
            Some(Place {
                kind,
                from,
                at: unit(lat, lon),
                name,
            })
        })
        .collect();
    // The most important first, because a later name gives way to an earlier one.
    places.sort_by(|a, b| a.from.total_cmp(&b.from));
    places
});

struct Reader(&'static [u8]);

impl Reader {
    fn take<const N: usize>(&mut self) -> [u8; N] {
        let (now, rest) = self.0.split_first_chunk().expect("bundled map is complete");
        self.0 = rest;
        *now
    }

    fn short(&mut self) -> u16 {
        u16::from_le_bytes(self.take())
    }

    fn piece(&mut self, count: u16) -> Piece {
        let points: Vec<Unit> = (0..count)
            .map(|_| {
                let lon = f64::from(i16::from_le_bytes(self.take())) / 32767.0 * 180.0;
                let lat = f64::from(i16::from_le_bytes(self.take())) / 32767.0 * 90.0;
                unit(lat, lon)
            })
            .collect();
        let n = points.len().max(1) as f32;
        let middle = [0, 1, 2].map(|i| points.iter().map(|p| p[i]).sum::<f32>() / n);
        let reach = points
            .iter()
            .map(|p| {
                (0..3)
                    .map(|i| (p[i] - middle[i]).powi(2))
                    .sum::<f32>()
                    .sqrt()
            })
            .fold(0.0, f32::max);
        Piece {
            points,
            middle,
            reach,
        }
    }

    fn level(&mut self) -> Level {
        let cells = u32::from_le_bytes(self.take());
        let land = (0..cells)
            .map(|_| {
                let (points, corners) = (self.short(), self.short());
                let piece = self.piece(points);
                (piece, (0..corners).map(|_| self.short()).collect())
            })
            .collect();
        let count = u32::from_le_bytes(self.take());
        let lines = (0..count)
            .map(|_| {
                let (kind, points) = (self.short(), self.short());
                (kind, self.piece(points))
            })
            .collect();
        Level { land, lines }
    }
}

/// A place on the unit sphere: X toward 0°E, Y toward 90°E, Z toward the North Pole.
pub fn unit(lat_deg: f64, lon_deg: f64) -> Unit {
    let (slat, clat) = lat_deg.to_radians().sin_cos();
    let (slon, clon) = lon_deg.to_radians().sin_cos();
    [(clat * clon) as f32, (clat * slon) as f32, slat as f32]
}

/// How the globe is turned and how large it is drawn.
pub struct GlobeView {
    pub rect: Rect,
    pub center: Pos2,
    pub radius: f32,
    pub zoom: f32,
    pub alpha: f32,
    yaw: (f32, f32),
    pitch: (f32, f32),
}

impl GlobeView {
    pub fn new(rect: Rect, yaw: f32, pitch: f32, zoom: f32, alpha: f32) -> Self {
        Self {
            rect,
            center: rect.center(),
            radius: full_radius(rect) * zoom,
            zoom,
            alpha,
            yaw: yaw.sin_cos(),
            pitch: pitch.sin_cos(),
        }
    }

    /// Right, up and toward the viewer, in Earth radii.
    fn turned(&self, p: Unit) -> (f32, f32, f32) {
        let ((slon, clon), (slat, clat)) = (self.yaw, self.pitch);
        let x = p[0] * clon + p[1] * slon;
        let right = -p[0] * slon + p[1] * clon;
        (right, p[2] * clat - x * slat, x * clat + p[2] * slat)
    }

    /// Where a point is on screen, and how far it is toward the viewer.
    pub fn project(&self, p: Unit) -> (Pos2, f32) {
        let (right, up, depth) = self.turned(p);
        (self.center + vec2(right, -up) * self.radius, depth)
    }

    fn shows(&self, piece: &Piece) -> bool {
        let (pos, depth) = self.project(piece.middle);
        depth + piece.reach > 0.0
            && self
                .rect
                .expand(piece.reach * self.radius + 2.0)
                .contains(pos)
    }

    fn line(&self, painter: &Painter, points: impl Iterator<Item = Unit>, stroke: Stroke) {
        let mut run = Vec::new();
        for p in points {
            let (pos, depth) = self.project(p);
            if depth >= 0.0 {
                run.push(pos);
            } else if run.len() > 1 {
                painter.line(std::mem::take(&mut run), stroke);
            } else {
                run.clear();
            }
        }
        if run.len() > 1 {
            painter.line(run, stroke);
        }
    }

    pub fn draw_ground(&self, painter: &Painter) {
        let faded = |c: Color32, share: f32| c.gamma_multiply(share * self.alpha);
        painter.circle_filled(self.center, self.radius, faded(OCEAN, 1.0));

        let level = &LEVELS[usize::from(self.zoom >= DETAIL_ZOOM)];
        let mut mesh = Mesh::default();
        let color = faded(LAND, 1.0);
        for (piece, corners) in &level.land {
            if !self.shows(piece) {
                continue;
            }
            let base = mesh.vertices.len() as u32;
            let mut front = Vec::with_capacity(piece.points.len());
            for &p in &piece.points {
                let (right, up, depth) = self.turned(p);
                // A corner just past the edge is drawn on the edge.
                let shrink = if depth < 0.0 {
                    1.0 / right.hypot(up).max(1e-6)
                } else {
                    1.0
                };
                front.push(depth >= 0.0);
                mesh.vertices.push(Vertex::untextured(
                    self.center + vec2(right, -up) * (shrink * self.radius),
                    color,
                ));
            }
            for t in corners.as_chunks::<3>().0 {
                if t.iter().any(|&i| front[usize::from(i)]) {
                    mesh.indices.extend(t.map(|i| base + u32::from(i)));
                }
            }
        }
        painter.add(Shape::mesh(mesh));

        let grid = Stroke::new(0.7, faded(outline(), 0.2));
        for lat in (-60..=60).step_by(30) {
            let ring = (-180..=180).step_by(4);
            self.line(painter, ring.map(|lon| unit(lat.into(), lon.into())), grid);
        }
        for lon in (0..360).step_by(30) {
            let arc = (-84..=84).step_by(4);
            self.line(painter, arc.map(|lat| unit(lat.into(), lon.into())), grid);
        }

        for (kind, piece) in &level.lines {
            if self.shows(piece) {
                let stroke = match kind {
                    0 => Stroke::new(1.3, faded(COAST, 0.95)),
                    1 => Stroke::new(1.0, faded(BORDER, 0.6)),
                    _ => Stroke::new(0.8, faded(BORDER, 0.35)),
                };
                self.line(painter, piece.points.iter().copied(), stroke);
            }
        }
        painter.circle_stroke(
            self.center,
            self.radius,
            Stroke::new(1.2, faded(COAST, 0.45)),
        );
    }

    /// Names of countries, states and cities: more of them the closer the view is.
    /// `taken` holds what other labels already cover.
    pub fn draw_names(&self, painter: &Painter, taken: &mut Vec<Rect>) {
        let level = (std::f32::consts::TAU * self.radius / 256.0).log2();
        let mut drawn = 0;
        for place in PLACES.iter() {
            if drawn >= MOST_NAMES || place.from > level + 0.4 {
                break;
            }
            let (size, color, wanted) = match place.kind {
                Kind::Country => (12.5, muted(), level < place.from + 3.6),
                Kind::State => (
                    11.0,
                    muted(),
                    level >= place.from && level < place.from + 4.0,
                ),
                Kind::City => (
                    11.5,
                    PLACE,
                    level >= CITIES_FROM && place.from <= level - 0.2,
                ),
            };
            if !wanted {
                continue;
            }
            let (pos, depth) = self.project(place.at);
            // Names close to the edge of the globe would pile up.
            if depth < 0.35 || !self.rect.contains(pos) {
                continue;
            }
            let city = place.kind == Kind::City;
            let (at, align) = if city {
                (pos + vec2(6.0, 0.0), Align2::LEFT_CENTER)
            } else {
                (pos, Align2::CENTER_CENTER)
            };
            let text = if place.kind == Kind::Country {
                place.name.to_uppercase()
            } else {
                place.name.to_owned()
            };
            let galley = painter.layout_no_wrap(text, FontId::proportional(size), color);
            let space = align.anchor_size(at, galley.size()).expand(3.0);
            if taken.iter().any(|t| t.intersects(space)) || !self.rect.contains_rect(space) {
                continue;
            }
            taken.push(space);
            drawn += 1;
            if city {
                painter.circle_filled(pos, 2.2, color.gamma_multiply(self.alpha));
            }
            outlined_text(
                painter,
                at,
                align,
                &galley.job.text,
                size,
                color,
                self.alpha,
            );
        }
    }
}

/// The radius of the whole globe inside `rect`.
pub fn full_radius(rect: Rect) -> f32 {
    rect.width().min(rect.height()) * 0.36
}

/// Text that stays readable over the map and the satellites.
pub fn outlined_text(
    painter: &Painter,
    at: Pos2,
    align: Align2,
    text: &str,
    size: f32,
    color: Color32,
    alpha: f32,
) -> Rect {
    let font = FontId::proportional(size);
    let dark = Color32::from_rgb(8, 12, 20).gamma_multiply(0.85 * alpha);
    for offset in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
        painter.text(at + Vec2::from(offset), align, text, font.clone(), dark);
    }
    painter.text(at, align, text, font, color.gamma_multiply(alpha))
}
