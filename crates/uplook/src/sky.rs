//! The obstruction dome, drawn with OpenGL inside egui. The shaders and geometry
//! come from the original's WebGL view, styled for a Material 3 dark surface.

use crate::look::{SPACE_BG, SPACE_MUTED, SPACE_OUTLINE, SPACE_PRIMARY};
use eframe::glow::{self, HasContext};
use eframe::{egui, egui_glow};
use serde_json::Value;
use std::f32::consts::PI;
use std::sync::{Arc, Mutex};

const DOME_LIFT: f32 = 0.18;
const DEFAULT_YAW: f32 = 0.6;
const DEFAULT_PITCH: f32 = 0.45;
const DEFAULT_DISTANCE: f32 = 3.05;
const PITCH: std::ops::RangeInclusive<f32> = 0.05..=1.35;
const DISTANCE: std::ops::RangeInclusive<f32> = 0.8..=5.5;
/// Lost fractions that separate clear from partial, and partial from obstructed.
const OBSTRUCTED_FLOOR: f64 = 0.005;
const PARTIAL_CEILING: f64 = 0.25;

const DOT_VERTEX: &str = "
in vec4 aData; uniform mat4 uMvp; uniform float uPointScale; out float vKind;
void main() {
  gl_Position = uMvp * vec4(aData.xyz, 1.0);
  float base = aData.w > 2.5 ? 1.85 : aData.w > 1.5 ? 1.55 : aData.w > 0.5 ? 1.15 : 0.95;
  gl_PointSize = clamp(uPointScale * base / gl_Position.w, 1.8, 15.0);
  vKind = aData.w;
}";
const DOT_FRAGMENT: &str = "
in float vKind; out vec4 color;
void main() {
  vec2 d = gl_PointCoord - 0.5;
  float r2 = dot(d, d);
  if (r2 > 0.25) discard;
  float edge = 1.0 - smoothstep(0.14, 0.25, r2);
  vec3 c = vKind < 0.5 ? vec3(0.24, 0.25, 0.28)
         : vKind < 1.5 ? vec3(0.91, 0.92, 0.93)
         : vKind < 2.5 ? vec3(0.99, 0.84, 0.39)
         : vec3(0.95, 0.55, 0.51);
  float alpha = vKind < 0.5 ? 0.55 : 0.96;
  color = vec4(c, alpha * edge);
}";

/// Cells become points on the dome, `w` holding 0 unmapped, 1 clear, 2 partial,
/// 3 obstructed.
fn dome_points(map: &Value, boresight_azimuth_deg: f32, is_mini: bool) -> Vec<f32> {
    let Ok(size) = usize::try_from(map["numRows"].as_u64().unwrap_or(0)) else {
        return Vec::new();
    };
    let Some(cells) = map["snr"]
        .as_array()
        .filter(|c| size > 1 && size.checked_mul(size) == Some(c.len()))
    else {
        return Vec::new();
    };
    let max_theta = (map["maxThetaDeg"].as_f64().unwrap_or(80.0) as f32).to_radians();
    let dish_framed = match map["mapReferenceFrame"].as_str() {
        Some("FRAME_UT") => true,
        Some("FRAME_EARTH") => false,
        _ => is_mini,
    };
    let (sin, cos) = boresight_azimuth_deg.to_radians().sin_cos();
    let centre = (size - 1) as f32 / 2.0;
    let mut points = Vec::with_capacity(cells.len() * 4);
    for (index, cell) in cells.iter().enumerate() {
        let right = ((index % size) as f32 - centre) / centre;
        let up = (centre - (index / size) as f32) / centre;
        // A dish-framed grid has the boresight at the bottom; turn it to north.
        let (east, north) = if dish_framed {
            (right * cos - up * sin, -right * sin - up * cos)
        } else {
            (right, up)
        };
        let radial = east.hypot(north);
        if radial > 1.0 {
            continue;
        }
        let usable = cell.as_f64().unwrap_or(-1.0);
        let kind = match 1.0 - usable {
            _ if usable < 0.0 => 0.0,
            lost if lost <= OBSTRUCTED_FLOOR => 1.0,
            lost if lost <= PARTIAL_CEILING => 2.0,
            _ => 3.0,
        };
        let zenith = radial * max_theta;
        let spread = if radial == 0.0 {
            0.0
        } else {
            zenith.sin() / radial
        };
        points.extend([
            east * spread,
            zenith.cos() + DOME_LIFT,
            -north * spread,
            kind,
        ]);
    }
    points
}

type Mat4 = [f32; 16];

fn perspective(fov_y: f32, aspect: f32, near: f32, far: f32) -> Mat4 {
    let f = 1.0 / (fov_y / 2.0).tan();
    let nf = 1.0 / (near - far);
    let mut m = [0.0; 16];
    (m[0], m[5], m[10], m[11], m[14]) = (
        f / aspect,
        f,
        (far + near) * nf,
        -1.0,
        2.0 * far * near * nf,
    );
    m
}

fn look_at(eye: [f32; 3], target: [f32; 3]) -> Mat4 {
    let unit = |v: [f32; 3]| {
        let length = v.iter().map(|c| c * c).sum::<f32>().sqrt().max(1e-6);
        v.map(|c| c / length)
    };
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let z = unit([eye[0] - target[0], eye[1] - target[1], eye[2] - target[2]]);
    // Up is always +y here, which leaves a short cross product.
    let x = unit([z[2], 0.0, -z[0]]);
    let y = [
        z[1] * x[2] - z[2] * x[1],
        z[2] * x[0] - z[0] * x[2],
        z[0] * x[1] - z[1] * x[0],
    ];
    [
        x[0],
        y[0],
        z[0],
        0.0,
        x[1],
        y[1],
        z[1],
        0.0,
        x[2],
        y[2],
        z[2],
        0.0,
        -dot(x, eye),
        -dot(y, eye),
        -dot(z, eye),
        1.0,
    ]
}

fn multiply(a: &Mat4, b: &Mat4) -> Mat4 {
    std::array::from_fn(|i| (0..4).map(|k| a[k * 4 + i % 4] * b[i / 4 * 4 + k]).sum())
}

fn project(rect: egui::Rect, mvp: &Mat4, world: [f32; 3]) -> Option<egui::Pos2> {
    let at = [world[0], world[1], world[2], 1.0];
    let row = |r: usize| (0..4).map(|c| mvp[c * 4 + r] * at[c]).sum::<f32>();
    let (x, y, w) = (row(0), row(1), row(3));
    (w > 0.0).then(|| {
        rect.center() + egui::vec2(x / w * rect.width() / 2.0, -y / w * rect.height() / 2.0)
    })
}

/// The GPU side, touched only from paint callbacks and on exit.
struct Dome {
    program: glow::Program,
    array: glow::VertexArray,
    buffer: glow::Buffer,
    points: i32,
}

pub struct Sky {
    dome: Arc<Mutex<Dome>>,
    drawn: Option<Arc<Value>>,
    last_boresight_az: Option<f32>,
    yaw: f32,
    pitch: f32,
    distance: f32,
}

impl Sky {
    pub fn new(gl: &glow::Context) -> Result<Self, String> {
        let version = egui_glow::ShaderVersion::get(gl);
        if !version.is_new_shader_interface() {
            return Err("this graphics driver is too old for the 3D view".into());
        }
        let precision = "precision highp float;\n";
        // SAFETY: plain GL object creation on the current context.
        unsafe {
            let program = gl.create_program()?;
            for (kind, source) in [
                (glow::VERTEX_SHADER, DOT_VERTEX),
                (glow::FRAGMENT_SHADER, DOT_FRAGMENT),
            ] {
                let shader = gl.create_shader(kind)?;
                let header = version.version_declaration();
                gl.shader_source(shader, &format!("{header}{precision}{source}"));
                gl.compile_shader(shader);
                if !gl.get_shader_compile_status(shader) {
                    return Err(gl.get_shader_info_log(shader));
                }
                gl.attach_shader(program, shader);
                gl.delete_shader(shader);
            }
            gl.bind_attrib_location(program, 0, "aData");
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                return Err(gl.get_program_info_log(program));
            }
            let array = gl.create_vertex_array()?;
            let buffer = gl.create_buffer()?;
            gl.bind_vertex_array(Some(array));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer));
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 4, glow::FLOAT, false, 16, 0);
            gl.bind_vertex_array(None);
            let dome = Arc::new(Mutex::new(Dome {
                program,
                array,
                buffer,
                points: 0,
            }));
            Ok(Self {
                dome,
                drawn: None,
                last_boresight_az: None,
                yaw: DEFAULT_YAW,
                pitch: DEFAULT_PITCH,
                distance: DEFAULT_DISTANCE,
            })
        }
    }

    /// Whether the last frame had a dome to draw.
    pub fn has_points(&self) -> bool {
        self.dome.lock().is_ok_and(|dome| dome.points > 0)
    }

    /// Whether the user has orbited or zoomed away from the default camera.
    pub fn is_moved(&self) -> bool {
        (self.yaw - DEFAULT_YAW).abs() > 0.02
            || (self.pitch - DEFAULT_PITCH).abs() > 0.02
            || (self.distance - DEFAULT_DISTANCE).abs() > 0.05
    }

    pub fn reset_view(&mut self) {
        self.yaw = DEFAULT_YAW;
        self.pitch = DEFAULT_PITCH;
        self.distance = DEFAULT_DISTANCE;
    }

    pub fn show(&mut self, ui: &mut egui::Ui, map: Option<&Arc<Value>>, status: &Value) {
        let (rect, response) =
            ui.allocate_exact_size(ui.available_size(), egui::Sense::click_and_drag());
        let drag = response.drag_delta();
        self.yaw -= drag.x * 0.006;
        self.pitch = (self.pitch + drag.y * 0.006).clamp(*PITCH.start(), *PITCH.end());
        if response.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta().y);
            let zoomed = self.distance * (-scroll * 0.002).exp();
            self.distance = zoomed.clamp(*DISTANCE.start(), *DISTANCE.end());
        }

        let azimuth = status["boresightAzimuthDeg"].as_f64().unwrap_or(0.0) as f32;
        let az_changed = self
            .last_boresight_az
            .is_none_or(|prev| (azimuth - prev).abs() > 0.01);
        let changed = match (map, &self.drawn) {
            (Some(new), Some(old)) => !Arc::ptr_eq(new, old) || az_changed,
            (new, old) => new.is_some() != old.is_some(),
        };
        let upload = changed.then(|| {
            self.drawn = map.cloned();
            self.last_boresight_az = Some(azimuth);
            let is_mini = uplook_core::alignment::is_mini(status);
            map.map_or_else(Vec::new, |map| dome_points(map, azimuth, is_mini))
        });

        let target = [0.0, 0.48, 0.0];
        let (flat, height) = (
            self.distance * self.pitch.cos(),
            self.distance * self.pitch.sin(),
        );
        let eye = [
            flat * self.yaw.sin(),
            target[1] + height,
            flat * self.yaw.cos(),
        ];
        let aspect = rect.width().max(1.0) / rect.height().max(1.0);
        let mvp = multiply(&perspective(0.9, aspect, 0.12, 90.0), &look_at(eye, target));

        // Recessed Material dark surface (no harsh border)
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 12.0, SPACE_BG);

        // Subtle neutral horizon ring beneath the dome
        self.horizon_ring(&painter, rect, &mvp);

        let dome = self.dome.clone();
        // The callback may run more than once, so the upload is taken by the first.
        let upload = Mutex::new(upload);
        let paint = egui_glow::CallbackFn::new(move |info, painter| {
            let (Ok(mut dome), Ok(mut upload)) = (dome.lock(), upload.lock()) else {
                return;
            };
            let gl = painter.gl();
            let height = info.viewport_in_pixels().height_px as f32;
            // SAFETY: objects created in `new` on this same context.
            unsafe { dome.paint(gl, upload.take(), &mvp, height) }
        });
        painter.add(egui::PaintCallback {
            rect,
            callback: Arc::new(paint),
        });
        self.compass(&painter, rect, &mvp);
    }

    fn horizon_ring(&self, painter: &egui::Painter, rect: egui::Rect, mvp: &Mat4) {
        let steps = 72;
        let ring_r = 1.06;
        let y = DOME_LIFT + 0.02;
        let mut pts = Vec::with_capacity(steps + 1);
        for i in 0..=steps {
            let a = (i as f32 / steps as f32) * 2.0 * PI;
            if let Some(p) = project(rect, mvp, [a.sin() * ring_r, y, -a.cos() * ring_r]) {
                pts.push(p);
            }
        }
        if pts.len() >= 2 {
            painter.line(
                pts,
                egui::Stroke::new(1.0, SPACE_OUTLINE.gamma_multiply(0.55)),
            );
        }
        let axis_stroke = egui::Stroke::new(1.0, SPACE_OUTLINE.gamma_multiply(0.3));
        for (a, b) in [
            ([0.0, y, -ring_r], [0.0, y, ring_r]),
            ([-ring_r, y, 0.0], [ring_r, y, 0.0]),
        ] {
            if let (Some(p0), Some(p1)) = (project(rect, mvp, a), project(rect, mvp, b)) {
                painter.line_segment([p0, p1], axis_stroke);
            }
        }
    }

    fn compass(&self, painter: &egui::Painter, rect: egui::Rect, mvp: &Mat4) {
        let font = egui::FontId::proportional(12.0);
        let y = DOME_LIFT + 0.02;
        for (index, label) in ["N", "E", "S", "W"].into_iter().enumerate() {
            let bearing = index as f32 * PI / 2.0;
            let world = [bearing.sin() * 1.24, y, -bearing.cos() * 1.24];
            if let Some(on_screen) = project(rect, mvp, world) {
                let color = if index == 0 {
                    SPACE_PRIMARY
                } else {
                    SPACE_MUTED
                };
                painter.text(
                    on_screen,
                    egui::Align2::CENTER_CENTER,
                    label,
                    font.clone(),
                    color,
                );
            }
        }
    }

    pub fn destroy(&self, gl: &glow::Context) {
        if let Ok(dome) = self.dome.lock() {
            // SAFETY: called once, on exit, with the context still current.
            unsafe {
                gl.delete_program(dome.program);
                gl.delete_vertex_array(dome.array);
                gl.delete_buffer(dome.buffer);
            }
        }
    }
}

impl Dome {
    unsafe fn paint(&mut self, gl: &glow::Context, upload: Option<Vec<f32>>, mvp: &Mat4, h: f32) {
        // SAFETY: the caller holds the context these objects belong to. egui sets
        // its own state again after a callback.
        unsafe {
            if let Some(points) = upload {
                let bytes: Vec<u8> = points.iter().flat_map(|f| f.to_ne_bytes()).collect();
                gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.buffer));
                gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &bytes, glow::STATIC_DRAW);
                self.points = (points.len() / 4) as i32;
            }
            gl.enable(glow::DEPTH_TEST);
            gl.clear(glow::DEPTH_BUFFER_BIT);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA);
            gl.enable(glow::PROGRAM_POINT_SIZE);
            gl.use_program(Some(self.program));
            let at = |name| gl.get_uniform_location(self.program, name);
            gl.uniform_matrix_4_f32_slice(at("uMvp").as_ref(), false, mvp);
            gl.uniform_1_f32(at("uPointScale").as_ref(), h * 0.0085);
            gl.bind_vertex_array(Some(self.array));
            gl.draw_arrays(glow::POINTS, 0, self.points);
            gl.disable(glow::DEPTH_TEST);
        }
    }
}
