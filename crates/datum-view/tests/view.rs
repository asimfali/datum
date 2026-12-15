//! The viewer's geometry without a window: camera, anchored vertices, a headless picture.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

use datum_graph::{Evaluator, Value};
use datum_math::Vec3;
use datum_view::camera::Camera;
use datum_view::scene::{BodyMesh, Geometry, Scene, TRIANGLE_VERTEX};

fn model(model: &str) -> (datum_graph::Graph, datum_graph::Evaluation) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models");
    let g = datum_model::parse(&std::fs::read_to_string(root.join(model)).unwrap()).unwrap();
    let e = Evaluator::default().evaluate(&g);
    (g, e)
}

fn scene(name: &str) -> Scene {
    let (g, e) = model(name);
    Scene::new(&e.final_values(&g), &mut Default::default())
}

/// Where a flat face goes smoothly into a curved one a line is drawn, the start of the rib; a
/// face's seams with its own surface stay undrawn, so a ball has no edge at all.
#[test]
fn a_smooth_edge_is_drawn_where_a_transition_starts() {
    let s = scene("rib.json");
    let (lo, hi) = s.bounds.unwrap();
    let inside = |p: &Vec3| p.x > lo.x && p.x < hi.x && p.y > lo.y && p.y < hi.y;
    assert!(s.bodies[0].edges.iter().flatten().any(inside), "the rib's foot is not drawn");
    assert!(scene("revolve_ball.json").bodies[0].edges.is_empty());
}

/// A rib is one tool's surface: its foot, where a flat face meets a curved one, is drawn, but the
/// tangent seams of the tool's strips are not. A revolved body keeps its transitions.
#[test]
fn a_rib_shows_its_foot_but_not_the_seams_of_its_tool() {
    let (g, e) = model("rib.json");
    let rib = e
        .final_values(&g)
        .into_iter()
        .find_map(|v| match v {
            Value::Formed(f) => Some(&f.body),
            _ => None,
        })
        .unwrap();
    let formed = BodyMesh::new(rib, true);
    let plain = BodyMesh::new(rib, false);
    assert!(formed.edges.len() < plain.edges.len(), "the tool's seams are still drawn");
    assert_eq!(scene("rib.json").bodies[0].edges, formed.edges);

    let (g, e) = model("revolve_groove.json");
    let body = e.final_values(&g).into_iter().find_map(|v| v.body()).unwrap();
    let plain = BodyMesh::new(body, false);
    assert_eq!(scene("revolve_groove.json").bodies[0].edges, plain.edges);
    assert!(BodyMesh::new(body, true).edges.len() < plain.edges.len(), "the flag would have changed a revolve");
}

/// The quarter-round on the bush has a major radius of 22 and a tool radius of 8.
/// Check the line alone against the torus tangency points, without the fill masking gaps.
#[test]
fn a_rotating_bush_follows_the_round_over() {
    let mut s = scene("revolve_groove.json");
    s.context = std::mem::take(&mut s.bodies);
    s.faded = true;
    let size = 1024;
    for turn in [0.0, 26.0, -21.0] {
        let mut cam = Camera::default();
        cam.fit(s.bounds, 1.0);
        cam.orbit(turn, turn);
        let pixels = match datum_view::capture::picture(&s, &cam, size, size) {
            Ok(p) => p,
            Err(e) if e.contains("no GPU adapter") => return eprintln!("skipping: {e}"),
            Err(e) => panic!("{e}"),
        };
        let anchor = s.anchor();
        let (lo, hi) = s.bounds.unwrap();
        let radius = (hi - lo).dot(hi - lo).sqrt() * 0.5;
        let (matrix, _) = cam.matrices(anchor, 1.0, radius);
        for i in -30..=30 {
            let (sin, cos) = libm::sincos(f64::from(i) / 60.0);
            let normal = cam.right * cos + cam.up * sin;
            let radial = Vec3::new(0.0, normal.y, normal.z);
            let point = Vec3::new(52.0, 0.0, 0.0) + radial * (22.0 / radial.dot(radial).sqrt()) + normal * 8.0 - anchor;
            let [x, y, _] = project(&matrix, [point.x as f32, point.y as f32, point.z as f32]);
            let x = ((1.0 + x) * 0.5 * size as f32) as u32;
            let y = ((1.0 - y) * 0.5 * size as f32) as u32;
            assert!(
                (y - 1..=y + 1).any(|v| (x - 1..=x + 1).any(|u| pixels[((v * size + u) * 4) as usize] < 230)),
                "missing outline at {x},{y}, turn {turn}"
            );
        }
    }
}

/// A ball's outline is drawn though it has no edge: all its triangles can carry the contour, and in the picture some pixels are as dark as lines and no surface is.
#[test]
fn a_ball_is_outlined_from_any_view() {
    let s = scene("revolve_ball.json");
    let m = &s.bodies[0];
    assert_eq!(m.contours.len(), m.triangles.len());
    let (w, h) = (200, 200);
    for turn in [0.0, 1.0] {
        let mut cam = Camera::default();
        cam.fit(s.bounds, 1.0);
        cam.spin(turn);
        let rgba = match datum_view::capture::picture(&s, &cam, w, h) {
            Ok(p) => p,
            Err(e) if e.contains("no GPU adapter") => return eprintln!("skipping: {e}"),
            Err(e) => panic!("{e}"),
        };
        let dark = rgba.chunks(4).filter(|p| p[0] < 50).count();
        assert!(dark > 100, "{dark} dark pixels");
    }
}

/// #119: a pattern's copies are drawn with their sketch outside it too, as the profiles they make.
#[test]
fn pattern_copies_are_drawn_with_the_sketch() {
    let model = r#"{"format": "datum/1", "features": [{"name": "s", "op": "sketch", "sketch": {
        "points": {"o": [0, 0]}, "circles": {"hole": {"center": "o", "diameter": 4}},
        "patterns": {"row": {"of": "hole", "count": [3, 1], "step": [[10, 0], [0, 10]]}}}}]}"#;
    let g = datum_model::parse(model).unwrap();
    let e = Evaluator::default().evaluate(&g);
    let s = Scene::new(&e.final_values(&g), &mut Default::default());
    // The circle and its two copies, 64 chords each; the last copy's centre at x = 20.
    assert_eq!(s.sketch_lines.len(), 3 * 64);
    let right = s.sketch_lines.iter().flatten().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max);
    assert!((right - 22.0).abs() < 1e-9, "{right}");
}

/// A flange reads the face of another body, it does not take it apart (D305): both parts stay on
/// the screen, the flange and the body its wall reaches.
#[test]
fn a_flange_to_a_face_leaves_both_bodies_shown() {
    let (g, e) = model("flange-to-face.json");
    let shown: Vec<&str> = e.last_good(&g).into_iter().map(|(i, _)| g.nodes()[i as usize].name.as_str()).collect();
    assert_eq!(shown, ["sheet1", "flange1"]);
    assert_eq!(scene("flange-to-face.json").bodies.len(), 2);
}

/// Clip coordinates of `p` (relative to the anchor) under the column-major matrix `m`.
fn project(m: &[f32; 16], p: [f32; 3]) -> [f32; 3] {
    let c = |r: usize| m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2] + m[12 + r];
    let w = c(3);
    [c(0) / w, c(1) / w, c(2) / w]
}

#[test]
fn fit_fills_the_view_within_the_depth_range() {
    let s = scene("sketch_plate.json");
    let mut cam = Camera::default();
    cam.fit(s.bounds, 1.5);
    let anchor = s.anchor();
    let (lo, hi) = s.bounds.unwrap();
    let radius = (hi - lo).dot(hi - lo).sqrt() * 0.5;
    let (m, _) = cam.matrices(anchor, 1.5, radius);
    let centre = project(&m, [0.0; 3]);
    assert!(centre[0].abs() < 1e-5 && centre[1].abs() < 1e-5, "{centre:?}");
    // Every corner of the bounds is in view and between the near and far planes, and the
    // farthest one out is near the edge: the part fills the picture.
    let mut widest = 0.0f32;
    for k in 0..8 {
        let c = Vec3::new(if k & 1 == 0 { lo.x } else { hi.x }, if k & 2 == 0 { lo.y } else { hi.y }, if k & 4 == 0 { lo.z } else { hi.z }) - anchor;
        let p = project(&m, [c.x as f32, c.y as f32, c.z as f32]);
        assert!(p.iter().take(2).all(|v| v.abs() <= 1.0) && (0.0..=1.0).contains(&p[2]), "corner {k}: {p:?}");
        widest = widest.max(p[0].abs()).max(p[1].abs());
    }
    assert!(widest > 0.9, "{widest}");
}

/// D24: a site 10⁷ m from the origin goes to the GPU as small numbers, with its millimetres.
#[test]
fn far_models_are_drawn_relative_to_an_anchor() {
    let s = scene("far_site.json");
    let anchor = s.anchor();
    assert!(anchor.x.abs() > 1e6 || anchor.y.abs() > 1e6 || anchor.z.abs() > 1e6, "{anchor:?}");
    let g = Geometry::new(&s, anchor);
    let (lo, hi) = s.bounds.unwrap();
    let half = ((hi - lo) * 0.5).to_array().into_iter().fold(0.0f64, f64::max) as f32;
    for v in g.triangles.vertices.chunks(TRIANGLE_VERTEX as usize) {
        let x = f32::from_le_bytes([v[0], v[1], v[2], v[3]]);
        assert!(x.abs() <= half * 1.0001, "{x} beyond {half}");
    }
}

/// A picture of a real model: the part in the middle, background in the corners. Skipped where
/// wgpu finds no adapter at all (not even a software one).
#[test]
fn headless_picture() {
    let s = scene("sketch_plate.json");
    let mut cam = Camera::default();
    cam.fit(s.bounds, 160.0 / 120.0);
    let (w, h) = (160, 120);
    let rgba = match datum_view::capture::picture(&s, &cam, w, h) {
        Ok(p) => p,
        Err(e) if e.contains("no GPU adapter") => {
            eprintln!("skipping: {e}");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    assert_eq!(rgba.len(), (w * h * 4) as usize);
    let at = |x: u32, y: u32| &rgba[((y * w + x) * 4) as usize..((y * w + x) * 4 + 3) as usize];
    let background = datum_view::render::BACKGROUND.map(|c| (c * 255.0).round() as u8);
    assert_eq!(at(0, 0), background);
    assert_eq!(at(w - 1, h - 1), background);
    assert_ne!(at(w / 2, h / 2), background);
}

/// Standard views put the axes where a drawing has them: top shows +X right and +Y up, front
/// +X right and +Z up, right +Y right and +Z up.
#[test]
fn standard_views_follow_drawing_conventions() {
    let screen = |view: &str, p: [f32; 3]| {
        let cam = Camera::view(view).unwrap();
        let (m, _) = cam.matrices(cam.target, 1.0, 1.0);
        let q = project(&m, p);
        [q[0], q[1]]
    };
    let close = |a: [f32; 2], b: [f32; 2]| assert!((a[0] - b[0]).abs() < 1e-5 && (a[1] - b[1]).abs() < 1e-5, "{a:?} vs {b:?}");
    let right_up = |view: &str, right: [f32; 3], up: [f32; 3]| {
        let (r, u) = (screen(view, right), screen(view, up));
        assert!(r[0] > 0.0 && u[1] > 0.0, "{view}: {r:?} {u:?}");
        close([0.0, r[1]], [0.0, 0.0]);
        close([u[0], 0.0], [0.0, 0.0]);
    };
    right_up("top", [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]);
    right_up("front", [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]);
    right_up("right", [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]);
    right_up("back", [-1.0, 0.0, 0.0], [0.0, 0.0, 1.0]);
    right_up("left", [0.0, -1.0, 0.0], [0.0, 0.0, 1.0]);
    assert!(Camera::view("isometric").is_err());
}

/// A model ending in an unfold still shows its sheet: the blank is for export.
#[test]
fn an_unfold_does_not_hide_the_sheet() {
    let s = scene("rolled_perforation.json");
    assert!(!s.bodies.is_empty() && s.bounds.is_some());
}
