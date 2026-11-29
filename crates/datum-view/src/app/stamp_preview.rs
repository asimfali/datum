//! A shaded, depth-tested view of the reference sheet used to validate a stamp.

use std::sync::Arc;

use datum_math::Vec3;
use egui::{Color32, ColorImage, Rect, Sense, TextureHandle, TextureOptions, Ui, Vec2};
use serde::{Deserialize, Serialize};

use crate::camera::{Camera, clip};
use crate::scene::{BodyMesh, MeshCache, Scene};

const SIZE: [usize; 2] = [350, 250];
const ASPECT: f64 = SIZE[0] as f64 / SIZE[1] as f64;

#[derive(Serialize, Deserialize)]
struct Pose {
    right: Vec3,
    up: Vec3,
    zoom: f64,
}

pub(super) struct StampPreview {
    body: Arc<BodyMesh>,
    edges: Vec<[Vec3; 2]>,
    camera: Camera,
    distance: f64,
    radius: f64,
    texture: Option<TextureHandle>,
}

impl StampPreview {
    pub(super) const THUMBNAIL_SIZE: [usize; 2] = [70, 50];

    pub(super) fn new(value: &datum_graph::Value, cache: &mut MeshCache) -> Option<Self> {
        let solid = value.body()?;
        let scene = Scene::new(&[value], cache);
        let body = scene.bodies.first()?.clone();
        let (lo, hi) = scene.bounds?;
        let radius = (hi - lo).dot(hi - lo).sqrt() * 0.5;
        // The test sheet is deliberately oversized. Frame the forming with the nearby sheet.
        let half = (hi.x - lo.x).max(hi.y - lo.y) * 0.11;
        let mut camera = Camera::default();
        camera.fit(Some((Vec3::new(-half, -half, lo.z), Vec3::new(half, half, hi.z))), ASPECT);
        let distance = camera.distance;
        let chord = if solid.has_curves() { solid.chord() } else { 0.0 };
        let edges = (0..solid.edges().len() as datum_brep::Ix)
            .flat_map(|i| {
                let points = datum_brep::edge_points(solid, i, chord);
                points.windows(2).map(|w| [w[0], w[1]]).collect::<Vec<_>>()
            })
            .collect();
        Some(Self { body, edges, camera, distance, radius, texture: None })
    }

    pub(super) fn restore(&mut self, value: &serde_json::Value) {
        let Ok(Pose { right, up, zoom }) = serde_json::from_value(value.clone()) else { return };
        if right.dot(right).is_finite() && up.dot(up).is_finite() && right.cross(up).dot(right.cross(up)) > 0.0 && zoom.is_finite() {
            self.camera.set(right, up);
            self.camera.distance = self.distance * zoom.clamp(0.1, 8.0);
            self.texture = None;
        }
    }

    pub(super) fn pose(&self) -> Result<serde_json::Value, serde_json::Error> {
        serde_json::to_value(Pose { right: self.camera.right, up: self.camera.up, zoom: self.camera.distance / self.distance })
    }

    pub(super) fn thumbnail(&self, ctx: &egui::Context) -> TextureHandle {
        ctx.load_texture("stamp thumbnail", self.image(Self::THUMBNAIL_SIZE), TextureOptions::LINEAR)
    }

    fn texture(&mut self, ctx: &egui::Context) -> TextureHandle {
        if let Some(texture) = &self.texture {
            return texture.clone();
        }
        let texture = ctx.load_texture("stamp preview", self.image(SIZE), TextureOptions::LINEAR);
        self.texture = Some(texture.clone());
        texture
    }

    pub(super) fn show(&mut self, ui: &mut Ui) {
        let (rect, response) = ui.allocate_exact_size(Vec2::new(SIZE[0] as f32, SIZE[1] as f32), Sense::drag());
        let drag = response.drag_motion();
        let previous = self.camera;
        if response.dragged() && drag != Vec2::ZERO {
            self.camera.orbit(f64::from(drag.x), f64::from(drag.y));
        }
        if response.hovered() {
            let scroll = ui.input_mut(|input| std::mem::take(&mut input.smooth_scroll_delta.y));
            self.camera.zoom(libm::exp(-f64::from(scroll) * 0.006));
            self.camera.distance = self.camera.distance.clamp(self.distance * 0.1, self.distance * 8.0);
        }
        if previous != self.camera {
            self.texture = None;
        }
        Self::paint(ui, rect, &self.texture(ui.ctx()));
    }

    pub(super) fn paint(ui: &Ui, rect: Rect, image: &TextureHandle) {
        ui.painter().image(image.id(), rect, Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), Color32::WHITE);
    }

    fn image(&self, size: [usize; 2]) -> ColorImage {
        let [width, height] = size;
        let mut image = ColorImage::filled(size, Color32::from_gray(237));
        let mut depth = vec![f32::INFINITY; width * height];
        let (matrix, _) = self.camera.matrices(self.camera.target, ASPECT, self.radius);
        let project = |p| {
            let [x, y, z, _] = clip(&matrix, p - self.camera.target);
            [(x + 1.0) * width as f32 * 0.5, (1.0 - y) * height as f32 * 0.5, z]
        };
        let light = self.camera.back() * 0.85 + self.camera.up * 0.45 - self.camera.right * 0.2;
        let cross = |[ax, ay, _]: [f32; 3], [bx, by, _]: [f32; 3], x: f32, y: f32| (bx - ax) * (y - ay) - (by - ay) * (x - ax);
        for (triangle, normals) in self.body.triangles.iter().zip(&self.body.normals) {
            let [a, b, c] = triangle.map(project);
            let area = cross(a, b, c[0], c[1]);
            if area >= 0.0 {
                continue;
            }
            let range = |k: usize, limit: usize| {
                let lo = a[k].min(b[k]).min(c[k]).floor().max(0.0) as usize;
                let hi = (a[k].max(b[k]).max(c[k]).ceil().max(0.0) as usize).min(limit);
                lo..hi
            };
            let shade = normals.map(|[x, y, z]| {
                let normal = Vec3::new(f64::from(x), f64::from(y), f64::from(z));
                (116.0 + 107.0 * normal.dot(light).clamp(0.0, 1.0)) as f32
            });
            for y in range(1, height) {
                for x in range(0, width) {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let u = cross(b, c, px, py) / area;
                    let v = cross(c, a, px, py) / area;
                    let w = 1.0 - u - v;
                    if u >= 0.0 && v >= 0.0 && w >= 0.0 {
                        let z = u * a[2] + v * b[2] + w * c[2];
                        let i = y * width + x;
                        if z < depth[i] {
                            depth[i] = z;
                            image.pixels[i] = Color32::from_gray((u * shade[0] + v * shade[1] + w * shade[2]) as u8);
                        }
                    }
                }
            }
        }
        for edge in &self.edges {
            let [a, b] = edge.map(project);
            let delta = std::array::from_fn::<_, 3, _>(|k| b[k] - a[k]);
            let axis = usize::from(delta[1].abs() > delta[0].abs());
            let limit = size[axis] as f32;
            let steps = a[axis].min(b[axis]).floor().max(0.0) as usize..(a[axis].max(b[axis]).ceil().min(limit).max(0.0) as usize);
            if delta[axis] == 0.0 {
                continue;
            }
            // Half a pixel of depth slope allows a line to cover its own shaded face.
            let bias = 0.001 + 0.75 * (delta[2] / delta[axis]).abs();
            for pixel in steps {
                let t = ((pixel as f32 + 0.5 - a[axis]) / delta[axis]).clamp(0.0, 1.0);
                let [x, y, z] = std::array::from_fn(|k| a[k] + delta[k] * t);
                let minor = 1 - axis;
                let across = [x, y][minor];
                let first = across.floor();
                // A full pixel on the contour, plus coverage of its neighbour at thumbnail size.
                let neighbour = if across - first < 0.5 { first - 1.0 } else { first + 1.0 };
                let coverage = if size == Self::THUMBNAIL_SIZE { 0.5 - (across - first - 0.5).abs() } else { 0.5 };
                for (cell, opacity) in [(first, 1.0), (neighbour, 0.5 - coverage)] {
                    if opacity == 0.0 || !(0.0..size[minor] as f32).contains(&cell) {
                        continue;
                    }
                    let xy = if axis == 0 { [pixel, cell as usize] } else { [cell as usize, pixel] };
                    let i = xy[1] * width + xy[0];
                    if z <= depth[i] + bias {
                        let shade = f32::from(image.pixels[i].r());
                        image.pixels[i] = Color32::from_gray((shade + (57.0 - shade) * opacity) as u8);
                    }
                }
            }
        }
        image
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dimple_outline_has_dark_pixels_at_thumbnail_size() {
        let model: serde_json::Value = serde_json::from_str(include_str!("../../../../tests/models/stamp-dimple-sphere.json")).unwrap();
        let stamp = model["features"].as_array().unwrap().iter().find(|feature| feature["op"] == "component").unwrap();
        let part: datum_ops::PartDef = serde_json::from_value(stamp["part"].clone()).unwrap();
        let value = part.forming_preview().unwrap();
        let preview = StampPreview::new(&value, &mut MeshCache::default()).unwrap();
        let thumbnail = preview.image(StampPreview::THUMBNAIL_SIZE);
        let outline = thumbnail.pixels.iter().filter(|pixel| pixel.r() == 57).count();
        assert!(outline >= 40, "only {outline} solid contour pixels");
    }
}
