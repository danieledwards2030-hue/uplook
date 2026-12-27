//! A small picture of a Starlink satellite: a flat body between two long solar panels.

use eframe::egui::{
    self, Color32, ColorImage, Mesh, Pos2, Rect, Shape, TextureFilter, TextureHandle,
    TextureOptions, TextureWrapMode, Vec2, epaint::Vertex, pos2, vec2,
};

const WIDTH: usize = 192;
const HEIGHT: usize = 64;
/// Points sampled along each side of a pixel, for smooth edges.
const SAMPLES: usize = 3;

/// The picture, handed to the graphics card once.
#[derive(Default)]
pub struct SatelliteIcon(Option<TextureHandle>);

impl SatelliteIcon {
    /// A batch to add satellites to. One batch draws thousands of them quickly.
    pub fn batch(&mut self, ctx: &egui::Context) -> SatelliteBatch {
        let texture = self.0.get_or_insert_with(|| {
            let options = TextureOptions {
                magnification: TextureFilter::Linear,
                minification: TextureFilter::Linear,
                wrap_mode: TextureWrapMode::ClampToEdge,
                mipmap_mode: Some(TextureFilter::Linear),
            };
            ctx.load_texture("starlink-satellite", picture(), options)
        });
        SatelliteBatch(Mesh::with_texture(texture.id()))
    }
}

pub struct SatelliteBatch(Mesh);

impl SatelliteBatch {
    /// `width` is from the tip of one panel to the other. The panels lie across `heading`.
    pub fn add(&mut self, at: Pos2, width: f32, heading: Vec2, tint: Color32) {
        let along = if heading.length_sq() > 1e-12 {
            heading.normalized()
        } else {
            vec2(0.0, -1.0)
        };
        let right = vec2(-along.y, along.x) * (width / 2.0);
        let down = -along * (width / 2.0 * HEIGHT as f32 / WIDTH as f32);
        let base = self.0.vertices.len() as u32;
        for (x, y) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
            self.0.vertices.push(Vertex {
                pos: at + right * (x * 2.0 - 1.0) + down * (y * 2.0 - 1.0),
                uv: pos2(x, y),
                color: tint,
            });
        }
        self.0.add_triangle(base, base + 1, base + 2);
        self.0.add_triangle(base, base + 2, base + 3);
    }

    pub fn draw(self, painter: &egui::Painter) {
        painter.add(Shape::mesh(self.0));
    }
}

fn picture() -> ColorImage {
    let mut pixels = Vec::with_capacity(WIDTH * HEIGHT);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let (mut sum, mut hits) = ([0.0_f32; 3], 0.0_f32);
            for i in 0..SAMPLES * SAMPLES {
                let step = |n: usize| (n as f32 + 0.5) / SAMPLES as f32;
                let at = pos2(x as f32 + step(i % SAMPLES), y as f32 + step(i / SAMPLES));
                if let Some(c) = color_at(at) {
                    for (s, v) in sum.iter_mut().zip(c) {
                        *s += v;
                    }
                    hits += 1.0;
                }
            }
            let share = hits / (SAMPLES * SAMPLES) as f32;
            let [r, g, b] = sum.map(|s| (s / hits.max(1.0)) as u8);
            pixels.push(Color32::from_rgba_unmultiplied(
                r,
                g,
                b,
                (share * 255.0) as u8,
            ));
        }
    }
    ColorImage::new([WIDTH, HEIGHT], pixels)
}

/// What is drawn at a point of the picture, if anything.
fn color_at(at: Pos2) -> Option<[f32; 3]> {
    let area = |x0, y0, x1, y1| Rect::from_min_max(pos2(x0, y0), pos2(x1, y1));
    let body = area(80.0, 8.0, 112.0, 56.0);
    if body.contains(at) {
        let p = at - body.min;
        if p.x < 2.0 || p.y < 2.0 || p.x > 30.0 || p.y > 46.0 {
            return Some([150.0, 158.0, 170.0]);
        }
        // Four flat antenna tiles.
        let seam = (p.x - 16.0).abs() < 1.2 || (p.y - 24.0).abs() < 1.2;
        return Some(if seam {
            [170.0, 178.0, 190.0]
        } else {
            [244.0, 247.0, 252.0]
        });
    }
    if area(74.0, 29.0, 118.0, 35.0).contains(at) {
        return Some([190.0, 197.0, 208.0]);
    }
    for panel in [area(4.0, 14.0, 74.0, 50.0), area(118.0, 14.0, 188.0, 50.0)] {
        if panel.contains(at) {
            let p = at - panel.min;
            let frame = p.x < 2.0 || p.y < 2.0 || p.x > 68.0 || p.y > 34.0;
            let fold = p.x % 11.67 < 1.6 || (p.y - 18.0).abs() < 0.9;
            return Some(if frame || fold {
                [168.0, 196.0, 236.0]
            } else {
                [70.0, 118.0, 200.0]
            });
        }
    }
    None
}
