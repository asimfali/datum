//! The reference sheet used to validate a stamp, shown at the scale of the forming.

use std::sync::Arc;

use datum_math::Vec3;
use egui::{Color32, Mesh, Pos2, Rect, Sense, Shape, Ui, Vec2};

use crate::camera::{Camera, clip};
use crate::scene::{BodyMesh, MeshCache, Scene};

pub(super) struct StampPreview {
    body: Arc<BodyMesh>,
    camera: Camera,
    radius: f64,
    thumbnail: Mesh,
    turned: Option<Mesh>,
}

impl StampPreview {
    pub(super) fn new(value: &datum_graph::Value, cache: &mut MeshCache) -> Option<Self> {
        let scene = Scene::new(&[value], cache);
        let body = scene.bodies.first()?.clone();
        let (lo, hi) = scene.bounds?;
        let radius = (hi - lo).dot(hi - lo).sqrt() * 0.5;
        // The test sheet is deliberately oversized. Frame the forming with the nearby sheet.
        let half = (hi.x - lo.x).max(hi.y - lo.y) * 0.11;
        let mut camera = Camera::default();
        camera.fit(Some((Vec3::new(-half, -half, lo.z), Vec3::new(half, half, hi.z))), 1.4);
        let thumbnail = Self::project(&body, &camera, radius, 1.4);
        Some(Self { body, camera, radius, thumbnail, turned: None })
    }

    pub(super) fn thumbnail(&self) -> Mesh {
        self.thumbnail.clone()
    }

    pub(super) fn show(&mut self, ui: &mut Ui) {
        let size = Vec2::new(350.0, 250.0);
        let (rect, response) = ui.allocate_exact_size(size, Sense::drag());
        let drag = response.drag_motion();
        if response.dragged() && drag != Vec2::ZERO {
            self.camera.orbit(f64::from(drag.x), f64::from(drag.y));
            self.turned = Some(Self::project(&self.body, &self.camera, self.radius, f64::from(size.x / size.y)));
        }
        Self::paint(ui, rect, self.turned.as_ref().unwrap_or(&self.thumbnail).clone());
    }

    pub(super) fn paint(ui: &Ui, rect: Rect, mut mesh: Mesh) {
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 3.0, Color32::from_rgb(235, 240, 246));
        for vertex in &mut mesh.vertices {
            vertex.pos = rect.min + vertex.pos.to_vec2() * rect.size();
        }
        painter.add(Shape::mesh(mesh));
    }

    fn project(body: &BodyMesh, camera: &Camera, radius: f64, aspect: f64) -> Mesh {
        let (matrix, _) = camera.matrices(camera.target, aspect, radius);
        let light = camera.back() * 0.85 + camera.up * 0.45 - camera.right * 0.2;
        let mut triangles: Vec<_> = body
            .triangles
            .iter()
            .zip(&body.normals)
            .filter_map(|(triangle, normals)| {
                let q = triangle.map(|p| clip(&matrix, p - camera.target));
                let points = q.map(|c| Pos2::new((1.0 + c[0]) * 0.5, (1.0 - c[1]) * 0.5));
                let [a, b, c] = points;
                let u = b - a;
                let v = c - a;
                if u.x * v.y - u.y * v.x >= 0.0 {
                    return None;
                }
                let shades = normals.map(|[x, y, z]| {
                    let normal = Vec3::new(f64::from(x), f64::from(y), f64::from(z));
                    let shade = 0.38 + 0.62 * normal.dot(light).clamp(0.0, 1.0);
                    Color32::from_rgb((136.0 * shade) as u8, (183.0 * shade) as u8, (224.0 * shade) as u8)
                });
                Some((q.iter().map(|p| p[2]).sum::<f32>(), points, shades))
            })
            .collect();
        triangles.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut mesh = Mesh::default();
        for (_, points, shades) in triangles {
            let first = mesh.vertices.len() as u32;
            for (point, shade) in points.into_iter().zip(shades) {
                mesh.colored_vertex(point, shade);
            }
            mesh.add_triangle(first, first + 1, first + 2);
        }
        mesh
    }
}
