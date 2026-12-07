//! The straight and curved spans of the test20 flange form one sheet body.

use std::path::Path;

use datum_brep::Surface;
use datum_model::Session;
use serde_json::json;

#[test]
fn the_profile_flange_builds_and_can_change_side_and_radius() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();
    let sheet = session.value("plate1").unwrap().body().unwrap().volume();
    let flange = session.value("flange1").unwrap().body().unwrap();
    assert_eq!(flange.shape(), (1, 0));
    assert_eq!(flange.faces().iter().filter(|face| matches!(face.surface, Surface::Torus(_))).count(), 6);
    let volume = flange.volume();
    assert!(volume > sheet);
    let original = flange.hash();

    session.execute("edit", &json!({"name": "flange1", "flip": true})).unwrap();
    let flipped = session.value("flange1").unwrap().body().unwrap();
    assert_eq!(flipped.shape(), (1, 0));
    assert_ne!(flipped.hash(), original);
    assert!((flipped.volume() - volume).abs() < 1e-8 * volume);

    session.execute("edit", &json!({"name": "flange1", "radius": 3.0})).unwrap();
    let widened = session.value("flange1").unwrap().body().unwrap();
    assert_eq!(widened.shape(), (1, 0));
    assert!(widened.volume() > volume);
    let desc = session.inspect();
    assert_eq!(desc["features"][4]["inputs"], json!(["plate1", "group1", "sketch3"]));
}

#[test]
fn the_blank_preserves_the_neutral_mid_angle_and_transverse_allowance() {
    use datum_ops::FlatPiece;
    use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2};

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();
    let base = session.flat_of("flange1").unwrap();
    assert_eq!(base.bend_curves.len(), 4);
    assert_eq!(base.bend_curves.iter().filter(|p| matches!(p, FlatPiece::Arc { .. })).count(), 3);
    assert!(base.overlaps.is_empty());

    let body = session.value("plate1").unwrap().body().unwrap();
    let group = session.value("group1").unwrap();
    let datum_ops::Value::EdgeGroup(ids) = group else { panic!("edge group") };
    let path = datum_ops::flange_path(body, ids).unwrap();
    let normal = body.faces().iter().find(|face| face.id == path.face).unwrap().surface.plane().unwrap().normal;
    for (&h, guide) in path.half_edges.iter().zip(&base.bend_curves) {
        let half = body.half_edges()[h as usize];
        let edge = &body.edges()[half.edge as usize];
        let from = body.point(half.origin);
        let to = body.point(body.half_edges()[half.twin as usize].origin);
        match (body.edge_arc(edge), guide) {
            (Some(arc), FlatPiece::Arc { radius, start, end, .. }) => {
                let forward = if h == edge.half { arc } else { arc.reversed() };
                let tangent = forward.axis.cross(from - forward.center);
                let outward = tangent.cross(normal);
                let sign = (from - forward.center).dot(outward).signum();
                let r = forward.radius + sign * FRAC_1_SQRT_2 * 3.0;
                assert!((radius - r).abs() < 1e-9);
                assert!(((end - start).rem_euclid(std::f64::consts::TAU) - forward.sweep(from, to)).abs() < 1e-9);
            }
            (None, FlatPiece::Line(a, b)) => {
                assert!((libm::hypot(b.x - a.x, b.y - a.y) - (to - from).dot(to - from).sqrt()).abs() < 1e-9);
            }
            other => panic!("path and bend guide differ: {other:?}"),
        }
    }

    let straight_rim = |flat: &datum_ops::Flat| {
        let [origin, x, _, _] = flat.frame.unwrap();
        flat.pieces
            .iter()
            .filter_map(|p| match p {
                FlatPiece::Line(a, b) if (a.x - b.x).abs() < 1e-9 => Some((origin + x * a.x).x),
                _ => None,
            })
            .fold(f64::NEG_INFINITY, f64::max)
    };
    assert!((straight_rim(&base) - (200.0 + FRAC_PI_2 * 3.0 + 20.0)).abs() < 1e-9);
    assert_eq!(base.dxf().matches("\n  8\nBEND\n").count(), 4);
    session.execute("set_flat", &json!({"feature": "flange1", "k_factor": 0.75})).unwrap();
    let thicker_allowance = session.flat_of("flange1").unwrap();
    assert!((straight_rim(&thicker_allowance) - (200.0 + FRAC_PI_2 * 3.5 + 20.0)).abs() < 1e-9);

    session.execute("set_flat", &json!({"feature": "flange1", "back": true})).unwrap();
    let back = session.flat_of("flange1").unwrap();
    assert!((back.size.x - thicker_allowance.size.x).abs() < 1e-9);
    assert!((back.size.y - thicker_allowance.size.y).abs() < 1e-9);
    let face = format!("{:?}", back.home.unwrap());
    session.execute("add", &json!({"name": "blank", "op": "unfold", "inputs": ["flange1"], "face": face, "k_factor": 0.75})).unwrap();
    assert_eq!(session.value("blank").unwrap().flat().unwrap().hash, back.hash);
}

#[test]
fn the_sketch_and_panel_cut_follow_the_flange_blank() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();
    let flat = session.flat_of("flange1").unwrap();
    let [o, x, y, _] = flat.frame.unwrap();
    let at = datum_math::Vec3::new(130.0, 55.0, 2.0) - o;
    let center = [at.dot(x), at.dot(y)];
    let reply = session
        .execute(
            "add",
            &json!({
                "name": "flat_sketch", "op": "sketch", "inputs": ["flange1"], "flat": "front", "k_factor": 0.5,
                "project": {"outline": {"blank": "outline"}, "bends": {"blank": "bends"}},
                "sketch": {"points": {"center": center}, "circles": {"hole": {"center": "center", "diameter": 10.0}},
                           "constraints": [{"type": "fix", "point": "center"}]}
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let sketch = session.value("flat_sketch").unwrap().sketch().unwrap();
    let arc_name = sketch.arcs.keys().find(|name| name.starts_with("bends.")).unwrap().clone();
    assert_eq!(sketch.arcs.keys().filter(|name| name.starts_with("bends.")).count(), 3);
    assert!(sketch.lines.keys().any(|name| name.starts_with("bends.")));
    assert!(sketch.lines.keys().any(|name| name.starts_with("outline.")));
    let placed_radius = |sketch: &datum_ops::Placed| {
        let a = &sketch.arcs[&arc_name];
        let p = sketch.solved.points[&a.from];
        let c = sketch.solved.points[&a.center];
        libm::hypot(p.x - c.x, p.y - c.y)
    };
    let before = placed_radius(sketch);

    let reply = session
        .execute(
            "add",
            &json!({
                "name": "cut1", "op": "extrude", "inputs": ["flange1", "flat_sketch"], "mode": "cut", "through": true, "wall": true
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let body = session.value("cut1").unwrap().body().unwrap();
    assert_eq!(body.shape(), (1, 1));
    let before_cut = session.flat_of("cut1").unwrap();
    assert_eq!(before_cut.bend_curves, flat.bend_curves);
    assert!(before_cut.pieces.len() > flat.pieces.len());
    assert_eq!(before_cut.counts()[2], 1);
    assert_eq!(before_cut.dxf().matches("\nCIRCLE\n").count(), 1);

    session.execute("set_flat", &json!({"feature": "flange1", "k_factor": 0.75})).unwrap();
    let sketch = session.value("flat_sketch").unwrap().sketch().unwrap();
    assert_eq!(sketch.k_factor, Some(0.75));
    let change = 0.5 * std::f64::consts::FRAC_1_SQRT_2;
    assert!((placed_radius(sketch) - before - change).abs() < 1e-9);
    let final_blank = session.flat_of("cut1").unwrap();
    assert_eq!(final_blank.k_factor, 0.75);
    assert_eq!(final_blank.counts()[2], 1);
    assert_eq!(final_blank.dxf().matches("\nCIRCLE\n").count(), 1);
    assert_eq!(session.value("cut1").unwrap().body().unwrap().shape(), (1, 1));
    let right = |flat: &datum_ops::Flat| flat.frame.unwrap()[0].x + flat.size.x;
    let before_edit = right(&final_blank);
    session
        .execute(
            "edit_sketch",
            &json!({
                "name": "sketch3",
                "remove_constraints": [{"type": "length", "line": "l1", "value": 20.0}],
                "add_constraints": [{"type": "length", "line": "l1", "value": 21.0}]
            }),
        )
        .unwrap();
    assert!(session.value("flat_sketch").unwrap().sketch().unwrap().arcs.contains_key(&arc_name));
    assert!((right(&session.flat_of("cut1").unwrap()) - before_edit - 1.0).abs() < 1e-9);
    assert_eq!(session.value("cut1").unwrap().body().unwrap().shape(), (1, 1));
}

#[test]
fn an_ordinary_flange_keeps_the_path_flange_in_the_blank() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();
    let first = session.flat_of("flange1").unwrap();
    let reply = session
        .execute(
            "add",
            &json!({
                "name":"flange2", "op":"flange", "inputs":["flange1"], "edges":["2ea09ae14507d6e7f5e3fbb46db24457"],
                "flip":true, "angle":90.0, "height":20.0, "radius":2.0
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let final_value = session.value("flange2").unwrap();
    assert_eq!(final_value.body().unwrap().shape(), (1, 0));
    let flat = session.flat_of("flange2").unwrap();
    assert_eq!(flat.bend_curves.len(), first.bend_curves.len() + 1);
    assert_eq!(flat.bend_curves.iter().filter(|p| matches!(p, datum_ops::FlatPiece::Arc { .. })).count(), 3);
    assert_eq!(flat.bend_geometry().count(), 5);
    assert_eq!(flat.dxf().matches("\n  8\nBEND\n").count(), 5);
    assert_ne!(flat.hash, first.hash);
    let back = session.value("flange2").unwrap().unfold_sheet(true, 0.5).unwrap();
    assert!((flat.size.x - back.size.x).abs() < 1e-9);
    assert!((flat.size.y - back.size.y).abs() < 1e-9);
}

#[allow(clippy::unwrap_used)]
fn tessellate_ok(body: &datum_brep::Body) {
    for f in 0..body.faces().len() as datum_brep::Ix {
        datum_brep::face_mesh(body, f, false, 0.1).unwrap();
    }
}

#[allow(clippy::unwrap_used)]
fn add_flat_circle_cut(session: &mut Session, flat_side: &str, name: &str, point_3d: datum_math::Vec3, diameter: f64) -> serde_json::Value {
    let flat = session.flat_of("flange1").unwrap();
    let [o, x, y, _] = flat.frame.unwrap();
    let at = point_3d - o;
    let center = [at.dot(x), at.dot(y)];
    let sketch_name = format!("{name}_sketch");
    let reply = session
        .execute(
            "add",
            &json!({
                "name": sketch_name, "op": "sketch", "inputs": ["flange1"], "flat": flat_side, "k_factor": 0.5,
                "sketch": {"points": {"center": center}, "circles": {"hole": {"center": "center", "diameter": diameter}},
                           "constraints": [{"type": "fix", "point": "center"}]}
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let reply = session
        .execute(
            "add",
            &json!({
                "name": name, "op": "extrude", "inputs": ["flange1", sketch_name], "mode": "cut", "through": true, "wall": true
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    reply
}

#[test]
fn cuts_across_cylindrical_bend_update_3d_and_blank() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();
    let uncut = session.value("flange1").unwrap().body().unwrap().volume();

    // 1. Hole strictly inside cylindrical bend l2.
    add_flat_circle_cut(&mut session, "front", "cut_in_bend", datum_math::Vec3::new(202.35, 80.0, 2.0), 3.0);
    let body = session.value("cut_in_bend").unwrap().body().unwrap();
    assert_eq!(body.shape(), (1, 1));
    assert!(body.volume() < uncut);
    tessellate_ok(body);
    let in_bend_flat = session.flat_of("cut_in_bend").unwrap();
    assert_eq!(in_bend_flat.counts()[2], 1);
    assert_eq!(in_bend_flat.dxf().matches("\nCIRCLE\n").count(), 1);

    // 2. Hole spanning Panel <-> Cylindrical Bend <-> Wall.
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();
    let base_flat = session.flat_of("flange1").unwrap();
    add_flat_circle_cut(&mut session, "front", "cut_span", datum_math::Vec3::new(202.35, 80.0, 2.0), 8.0);
    let body = session.value("cut_span").unwrap().body().unwrap();
    assert_eq!(body.shape(), (1, 1));
    assert!(body.volume() < uncut);
    tessellate_ok(body);

    let flat = session.flat_of("cut_span").unwrap();
    assert_eq!(flat.bend_curves.len(), 4);
    assert!(flat.pieces.len() > base_flat.pieces.len());
    assert_eq!(flat.counts()[2], 1);
    assert_eq!(flat.dxf().matches("\nCIRCLE\n").count(), 1);
    assert_eq!(flat.dxf().matches("\n  8\nBEND\n").count(), 4);

    // Associative update when K-factor and profile length change.
    session.execute("set_flat", &json!({"feature": "flange1", "k_factor": 0.75})).unwrap();
    let k_body = session.value("cut_span").unwrap().body().unwrap();
    assert_eq!(k_body.shape(), (1, 1));
    tessellate_ok(k_body);
    let k_flat = session.flat_of("cut_span").unwrap();
    assert_eq!(k_flat.counts()[2], 1);
    assert_eq!(k_flat.dxf().matches("\nCIRCLE\n").count(), 1);

    session
        .execute(
            "edit_sketch",
            &json!({
                "name": "sketch3",
                "remove_constraints": [{"type": "length", "line": "l1", "value": 20.0}],
                "add_constraints": [{"type": "length", "line": "l1", "value": 21.0}]
            }),
        )
        .unwrap();
    let edited = session.value("cut_span").unwrap().body().unwrap();
    assert_eq!(edited.shape(), (1, 1));
    tessellate_ok(edited);
}

#[test]
fn cuts_across_toroidal_bend_and_station_seam_update_3d_and_blank() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
    let (cx, cy, r_base) = (71.41011636407126_f64, 164.86084820556852_f64, 200.0 - 71.41011636407126_f64);
    let mid_r = r_base + 2.356;
    let inv_s2 = std::f64::consts::FRAC_1_SQRT_2;
    let torus_pt = datum_math::Vec3::new(cx + mid_r * inv_s2, cy + mid_r * inv_s2, 2.0);

    // 1. Hole strictly inside toroidal bend a1.
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();
    let uncut = session.value("flange1").unwrap().body().unwrap().volume();
    add_flat_circle_cut(&mut session, "front", "cut_torus", torus_pt, 3.0);
    let body = session.value("cut_torus").unwrap().body().unwrap();
    assert_eq!(body.shape(), (1, 1));
    assert!(body.volume() < uncut);
    tessellate_ok(body);
    let torus_flat = session.flat_of("cut_torus").unwrap();
    assert_eq!(torus_flat.counts()[2], 1);
    assert_eq!(torus_flat.dxf().matches("\nCIRCLE\n").count(), 1);

    // 2. Hole spanning Panel <-> Torus Bend a1 <-> Cylinder Wall.
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();
    let base_flat = session.flat_of("flange1").unwrap();
    add_flat_circle_cut(&mut session, "front", "cut_torus_span", torus_pt, 8.0);
    let body = session.value("cut_torus_span").unwrap().body().unwrap();
    assert_eq!(body.shape(), (1, 1));
    assert!(body.volume() < uncut);
    tessellate_ok(body);
    let flat = session.flat_of("cut_torus_span").unwrap();
    assert_eq!(flat.bend_curves.len(), 4);
    assert!(flat.pieces.len() > base_flat.pieces.len());
    assert_eq!(flat.counts()[2], 1);
    assert_eq!(flat.dxf().matches("\nCIRCLE\n").count(), 1);
    let back = session.value("cut_torus_span").unwrap().unfold_sheet(true, 0.5).unwrap();
    assert!((flat.size.x - back.size.x).abs() < 1e-9);
    assert!((flat.size.y - back.size.y).abs() < 1e-9);

    session.execute("set_flat", &json!({"feature": "flange1", "k_factor": 0.75})).unwrap();
    assert_eq!(session.value("cut_torus_span").unwrap().body().unwrap().shape(), (1, 1));
    let k_torus_flat = session.flat_of("cut_torus_span").unwrap();
    assert_eq!(k_torus_flat.counts()[2], 1);
    assert_eq!(k_torus_flat.dxf().matches("\nCIRCLE\n").count(), 1);
    session
        .execute(
            "edit_sketch",
            &json!({
                "name": "sketch3",
                "remove_constraints": [{"type": "length", "line": "l1", "value": 20.0}],
                "add_constraints": [{"type": "length", "line": "l1", "value": 21.0}]
            }),
        )
        .unwrap();
    assert_eq!(session.value("cut_torus_span").unwrap().body().unwrap().shape(), (1, 1));

    // 3. Hole crossing the station seam between cylindrical bend l2 and toroidal bend a1.
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();
    add_flat_circle_cut(&mut session, "front", "cut_seam", datum_math::Vec3::new(202.35, cy - 0.3, 2.0), 3.0);
    let seam_body = session.value("cut_seam").unwrap().body().unwrap();
    assert_eq!(seam_body.shape(), (1, 1));
    tessellate_ok(seam_body);
    let seam_flat = session.flat_of("cut_seam").unwrap();
    assert_eq!(seam_flat.counts()[2], 1);
    assert_eq!(seam_flat.dxf().matches("\nCIRCLE\n").count(), 1);

    // 4. Cut from a "flat": "back" sketch across toroidal bend a1.
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();
    session.execute("set_flat", &json!({"feature": "flange1", "back": true})).unwrap();
    add_flat_circle_cut(&mut session, "back", "cut_back", torus_pt, 3.0);
    let back_body = session.value("cut_back").unwrap().body().unwrap();
    assert_eq!(back_body.shape(), (1, 1));
    tessellate_ok(back_body);
    let back_flat = session.flat_of("cut_back").unwrap();
    assert_eq!(back_flat.counts()[2], 1);
    assert_eq!(back_flat.dxf().matches("\nCIRCLE\n").count(), 1);
}

#[test]
fn test20_cuts_across_panel_flange_and_torus_bend() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();
    let reply = session
        .execute(
            "add",
            &json!({
                "name":"flange2", "op":"flange", "inputs":["flange1"], "edges":["2ea09ae14507d6e7f5e3fbb46db24457"],
                "flip":true, "angle":90.0, "height":20.0, "radius":2.0
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let flat = session.flat_of("flange2").unwrap();
    let [o, x, y, _] = flat.frame.unwrap();
    let to_sketch = |p3: datum_math::Vec3| {
        let d = p3 - o;
        [d.dot(x), d.dot(y)]
    };
    let (cx, cy, r_base) = (71.41011636407126_f64, 164.86084820556852_f64, 200.0 - 71.41011636407126_f64);
    let mid_r = r_base + 2.356;
    let inv_s2 = std::f64::consts::FRAC_1_SQRT_2;
    let c3_pt = datum_math::Vec3::new(cx + mid_r * inv_s2, cy + mid_r * inv_s2, 2.0);
    // flange2 is on l5 (x = 0, y in [0, 35.51]); c1 crosses l5's bend line, c2 is on the panel, c3 crosses a1's torus bend.
    let c1_pt = to_sketch(datum_math::Vec3::new(0.0, 18.0, 2.0));
    let c2_pt = to_sketch(datum_math::Vec3::new(150.0, 40.0, 2.0));
    let c3_pt = to_sketch(c3_pt);

    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sketch4", "op": "sketch", "inputs": ["flange2"], "flat": "front", "k_factor": 0.44,
                "sketch": {
                    "points": {"p1": c1_pt, "p2": c2_pt, "p3": c3_pt},
                    "circles": {
                        "c1": {"center": "p1", "diameter": 16.0},
                        "c2": {"center": "p2", "diameter": 20.0},
                        "c3": {"center": "p3", "diameter": 8.0}
                    },
                    "constraints": [
                        {"type": "fix", "point": "p1"},
                        {"type": "fix", "point": "p2"},
                        {"type": "fix", "point": "p3"}
                    ]
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let reply = session
        .execute(
            "add",
            &json!({
                "name": "extrude1", "op": "extrude", "inputs": ["flange2", "sketch4"],
                "mode": "cut", "through": true, "wall": true
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let body = session.value("extrude1").unwrap().body().unwrap();
    assert_eq!(body.shape(), (1, 3));
    tessellate_ok(body);

    let cut_flat = session.flat_of("extrude1").unwrap();
    assert_eq!(cut_flat.counts()[2], 3);
    assert_eq!(cut_flat.dxf().matches("\nCIRCLE\n").count(), 3);

    session.execute("set_flat", &json!({"feature": "flange2", "k_factor": 0.5})).unwrap();
    let updated = session.value("extrude1").unwrap().body().unwrap();
    assert_eq!(updated.shape(), (1, 3));
    tessellate_ok(updated);
}

#[test]
fn sequential_cuts_and_rectangle_enclosing_station_seam_succeed() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();

    // First cut: circular hole crossing toroidal bend a1.
    let (cx, cy, r_base) = (71.41011636407126_f64, 164.86084820556852_f64, 200.0 - 71.41011636407126_f64);
    let mid_r = r_base + 2.356;
    let inv_s2 = std::f64::consts::FRAC_1_SQRT_2;
    add_flat_circle_cut(&mut session, "front", "extrude1", datum_math::Vec3::new(cx + mid_r * inv_s2, cy + mid_r * inv_s2, 2.0), 8.0);
    assert_eq!(session.value("extrude1").unwrap().body().unwrap().shape(), (1, 1));

    // Second cut: rectangle enclosing the a1 <-> a2 station bend seam at p3 = (78.38, 293.26).
    let flat = session.flat_of("extrude1").unwrap();
    let [o, x, y, _] = flat.frame.unwrap();
    let to_sketch = |px: f64, py: f64| {
        let d = datum_math::Vec3::new(px, py, 2.0) - o;
        [d.dot(x), d.dot(y)]
    };
    let reply = session
        .execute(
            "add",
            &json!({
                "name": "rect_sketch", "op": "sketch", "inputs": ["extrude1"], "flat": "front", "k_factor": 0.5,
                "sketch": {
                    "points": {
                        "p1": to_sketch(70.0, 290.0),
                        "p2": to_sketch(86.0, 290.0),
                        "p3": to_sketch(86.0, 302.0),
                        "p4": to_sketch(70.0, 302.0)
                    },
                    "lines": {
                        "l1": {"from": "p1", "to": "p2"},
                        "l2": {"from": "p2", "to": "p3"},
                        "l3": {"from": "p3", "to": "p4"},
                        "l4": {"from": "p4", "to": "p1"}
                    },
                    "constraints": [
                        {"type": "fix", "point": "p1"},
                        {"type": "fix", "point": "p2"},
                        {"type": "fix", "point": "p3"},
                        {"type": "fix", "point": "p4"}
                    ]
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let reply = session
        .execute(
            "add",
            &json!({
                "name": "extrude2", "op": "extrude", "inputs": ["extrude1", "rect_sketch"],
                "mode": "cut", "through": true, "wall": true
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let body = session.value("extrude2").unwrap().body().unwrap();
    assert_eq!(body.shape(), (1, 2));
    tessellate_ok(body);

    let cut_flat = session.flat_of("extrude2").unwrap();
    assert_eq!(cut_flat.counts()[2], 1);
    assert_eq!(cut_flat.dxf().matches("\nCIRCLE\n").count(), 1);

    session.execute("set_flat", &json!({"feature": "flange1", "k_factor": 0.75})).unwrap();
    let updated = session.value("extrude2").unwrap().body().unwrap();
    assert_eq!(updated.shape(), (1, 2));
    tessellate_ok(updated);
}

#[test]
fn notch_crossing_torus_bend_and_rim_updates_3d_and_blank() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();

    // First cut: circular hole inside panel / torus bend.
    let (cx, cy, r_base) = (71.41011636407126_f64, 164.86084820556852_f64, 200.0 - 71.41011636407126_f64);
    let mid_r = r_base + 2.356;
    let inv_s2 = std::f64::consts::FRAC_1_SQRT_2;
    add_flat_circle_cut(&mut session, "front", "extrude1", datum_math::Vec3::new(cx + mid_r * inv_s2, cy + mid_r * inv_s2, 2.0), 8.0);

    // Second cut: rectangular notch from Panel through toroidal Bend(1) and cylindrical Wall(1) out past Rim(1).
    let flat = session.flat_of("extrude1").unwrap();
    let [o, x, y, _] = flat.frame.unwrap();
    let to_sketch = |px: f64, py: f64| {
        let d = datum_math::Vec3::new(px, py, 2.0) - o;
        [d.dot(x), d.dot(y)]
    };
    let reply = session
        .execute(
            "add",
            &json!({
                "name": "notch_sketch", "op": "sketch", "inputs": ["extrude1"], "flat": "front", "k_factor": 0.5,
                "sketch": {
                    "points": {
                        "p1": to_sketch(170.0, 240.0),
                        "p2": to_sketch(210.0, 240.0),
                        "p3": to_sketch(210.0, 275.0),
                        "p4": to_sketch(170.0, 275.0)
                    },
                    "lines": {
                        "l1": {"from": "p1", "to": "p2"},
                        "l2": {"from": "p2", "to": "p3"},
                        "l3": {"from": "p3", "to": "p4"},
                        "l4": {"from": "p4", "to": "p1"}
                    },
                    "constraints": [
                        {"type": "fix", "point": "p1"},
                        {"type": "fix", "point": "p2"},
                        {"type": "fix", "point": "p3"},
                        {"type": "fix", "point": "p4"}
                    ]
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let reply = session
        .execute(
            "add",
            &json!({
                "name": "extrude2", "op": "extrude", "inputs": ["extrude1", "notch_sketch"],
                "mode": "cut", "through": true, "wall": true
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let body = session.value("extrude2").unwrap().body().unwrap();
    assert_eq!(body.shape(), (1, 1));
    tessellate_ok(body);

    let cut_flat = session.flat_of("extrude2").unwrap();
    assert_eq!(cut_flat.counts()[2], 1);
    assert_eq!(cut_flat.dxf().matches("\nCIRCLE\n").count(), 1);
    assert!(cut_flat.pieces.len() > flat.pieces.len());

    session.execute("set_flat", &json!({"feature": "flange1", "k_factor": 0.75})).unwrap();
    let updated = session.value("extrude2").unwrap().body().unwrap();
    assert_eq!(updated.shape(), (1, 1));
    tessellate_ok(updated);
}

#[allow(clippy::unwrap_used)]
fn add_flat_line_cut(session: &mut Session, input: &str, a: [f64; 2], b: [f64; 2], kerf: f64) {
    let flat = session.flat_of(input).unwrap();
    let [o, x, y, _] = flat.frame.unwrap();
    let to_sketch = |pt: [f64; 2]| {
        let d = datum_math::Vec3::new(pt[0], pt[1], 2.0) - o;
        [d.dot(x), d.dot(y)]
    };
    let reply = session
        .execute(
            "add",
            &json!({
                "name": "line_sketch", "op": "sketch", "inputs": [input], "flat": "front", "k_factor": 0.5,
                "sketch": {
                    "points": {
                        "p1": to_sketch(a),
                        "p2": to_sketch(b)
                    },
                    "lines": {
                        "l1": {"from": "p1", "to": "p2"}
                    },
                    "constraints": [
                        {"type": "fix", "point": "p1"},
                        {"type": "fix", "point": "p2"}
                    ]
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let reply = session
        .execute(
            "add",
            &json!({
                "name": "line_cut", "op": "extrude", "inputs": [input, "line_sketch"],
                "mode": "cut", "through": true, "wall": true, "kerf": kerf
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
}

#[test]
fn line_cut_crossing_torus_bend_updates_3d_and_closes_kerf_in_blank() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();

    let base_flat = session.flat_of("flange1").unwrap();
    let base_counts = base_flat.counts();
    let base_vol = session.value("flange1").unwrap().body().unwrap().volume();

    add_flat_line_cut(&mut session, "flange1", [165.0, 236.0], [182.0, 252.0], 0.2);

    let body = session.value("line_cut").unwrap().body().unwrap();
    assert_eq!(body.shape(), (1, 1));
    assert!(body.volume() < base_vol);
    tessellate_ok(body);

    let cut_flat = session.flat_of("line_cut").unwrap();
    assert_eq!(cut_flat.counts(), [base_counts[0] + 1, base_counts[1], base_counts[2]]);
    assert_eq!(cut_flat.dxf().matches("\nLINE\n").count(), base_flat.dxf().matches("\nLINE\n").count() + 1);
}

#[test]
fn line_cut_crossing_torus_bend_and_rim_closes_kerf_and_arc_in_blank() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();

    let base_flat = session.flat_of("flange1").unwrap();
    let base_counts = base_flat.counts();
    let base_vol = session.value("flange1").unwrap().body().unwrap().volume();

    add_flat_line_cut(&mut session, "flange1", [165.0, 236.0], [200.0, 268.0], 0.2);

    let body = session.value("line_cut").unwrap().body().unwrap();
    assert_eq!(body.shape(), (1, 0));
    assert!(body.volume() < base_vol);
    tessellate_ok(body);

    let cut_flat = session.flat_of("line_cut").unwrap();
    assert_eq!(cut_flat.counts(), [base_counts[0] + 1, base_counts[1] + 1, base_counts[2]]);

    let Some(datum_ops::FlatPiece::Line(_, cut_end)) = cut_flat.pieces.last() else {
        panic!("expected the closed cut line at the end of pieces");
    };
    let touching_arcs = cut_flat
        .pieces
        .iter()
        .filter(|p| match **p {
            datum_ops::FlatPiece::Arc { center, radius, start, end } => [start, end].into_iter().any(|t| {
                let pt = datum_math::Vec2::new(center.x + radius * libm::cos(t), center.y + radius * libm::sin(t));
                libm::hypot(pt.x - cut_end.x, pt.y - cut_end.y) < 1e-6
            }),
            _ => false,
        })
        .count();
    assert_eq!(touching_arcs, 2, "expected both split rim arcs to meet the closed cut line");
}

#[test]
fn line_cut_inside_panel_updates_3d_and_closes_kerf_in_blank() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();

    let base_flat = session.flat_of("flange1").unwrap();
    let base_counts = base_flat.counts();
    let base_vol = session.value("flange1").unwrap().body().unwrap().volume();

    add_flat_line_cut(&mut session, "flange1", [100.0, 150.0], [130.0, 150.0], 0.2);

    let body = session.value("line_cut").unwrap().body().unwrap();
    assert_eq!(body.shape(), (1, 1));
    assert!(body.volume() < base_vol);
    tessellate_ok(body);

    let cut_flat = session.flat_of("line_cut").unwrap();
    assert_eq!(cut_flat.counts(), [base_counts[0] + 1, base_counts[1], base_counts[2]]);
}

#[test]
#[allow(clippy::unwrap_used)]
fn test20_extrude4_line_and_arc_cut_tessellates_all_faces() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();

    let reply = session
        .execute(
            "add",
            &json!({
                "name": "flange2", "op": "flange", "inputs": ["flange1"], "edges": ["2ea09ae14507d6e7f5e3fbb46db24457"],
                "flip": true, "angle": 90.0, "height": 20.0, "radius": 2.0
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sketch4", "op": "sketch", "inputs": ["flange2"], "flat": "front", "k_factor": 0.44,
                "sketch": {
                    "points": {
                        "p1": [195.80844529003227, 40.7632256349239],
                        "p2": [67.3692047231343, 19.771096426123194]
                    },
                    "circles": {
                        "c1": {"center": "p1", "diameter": 39.442719},
                        "c2": {"center": "p2", "diameter": 19.517453}
                    },
                    "constraints": [
                        {"type": "fix", "point": "p1"},
                        {"type": "fix", "point": "p2"}
                    ]
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let reply = session
        .execute("add", &json!({"name": "extrude1", "op": "extrude", "inputs": ["flange2", "sketch4"], "mode": "cut", "through": true, "wall": true}))
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sketch5", "op": "sketch", "inputs": ["extrude1"], "flat": "front", "k_factor": 0.44,
                "sketch": {
                    "points": {
                        "p1": [102.2366683213667, 306.0491677854492],
                        "p2": [163.45650112533406, 306.0491677854492],
                        "p3": [163.45650112533406, 271.2086125311588],
                        "p4": [102.2366683213667, 271.2086125311588]
                    },
                    "lines": {
                        "l1": {"from": "p1", "to": "p2"},
                        "l2": {"from": "p4", "to": "p1"},
                        "l3": {"from": "p2", "to": "p3"},
                        "l4": {"from": "p3", "to": "p4"}
                    },
                    "constraints": [
                        {"type": "fix", "point": "p1"},
                        {"type": "fix", "point": "p2"},
                        {"type": "fix", "point": "p3"},
                        {"type": "fix", "point": "p4"}
                    ]
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let reply = session
        .execute(
            "add",
            &json!({"name": "extrude2", "op": "extrude", "inputs": ["extrude1", "sketch5"], "mode": "cut", "through": true, "wall": true}),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sketch6", "op": "sketch", "inputs": ["extrude2"], "flat": "front", "k_factor": 0.44,
                "sketch": {
                    "points": {
                        "p1": [205.76288964840094, 240.3498350202159],
                        "p2": [245.58066708187565, 240.3498350202159],
                        "p3": [245.58066708187565, 303.0628344779385],
                        "p4": [205.76288964840094, 303.0628344779385]
                    },
                    "lines": {
                        "l1": {"from": "p1", "to": "p2"},
                        "l2": {"from": "p4", "to": "p1"},
                        "l3": {"from": "p2", "to": "p3"},
                        "l4": {"from": "p3", "to": "p4"}
                    },
                    "constraints": [
                        {"type": "fix", "point": "p1"},
                        {"type": "fix", "point": "p2"},
                        {"type": "fix", "point": "p3"},
                        {"type": "fix", "point": "p4"}
                    ]
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let reply = session
        .execute(
            "add",
            &json!({"name": "extrude3", "op": "extrude", "inputs": ["extrude2", "sketch6"], "mode": "cut", "through": true, "wall": true}),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sketch7", "op": "sketch", "inputs": ["extrude3"], "flat": "front", "k_factor": 0.44,
                "sketch": {
                    "points": {
                        "p1": [73.0715070121825, 213.32530279169885],
                        "p2": [48.477303140610196, 240.3498350202159],
                        "p3": [32.55555781278596, 273.19950140283254],
                        "p4": [96.15970456437371, 283.74413660463745]
                    },
                    "lines": {
                        "l1": {"from": "p1", "to": "p2"}
                    },
                    "arcs": {
                        "a1": {"center": "p4", "from": "p3", "to": "p2"}
                    },
                    "constraints": [
                        {"type": "fix", "point": "p1"},
                        {"type": "fix", "point": "p2"},
                        {"type": "fix", "point": "p3"},
                        {"type": "fix", "point": "p4"}
                    ]
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    for kerf in [0.2, 0.1, 0.5] {
        let name = format!("extrude4_{}", (kerf * 10.0) as u32);
        let reply = session
            .execute(
                "add",
                &json!({
                    "name": name, "op": "extrude", "inputs": ["extrude3", "sketch7"],
                    "mode": "cut", "through": true, "wall": true, "kerf": kerf
                }),
            )
            .unwrap();
        assert_eq!(reply["failed"], json!([]), "kerf={kerf}: {reply}");
        let body = session.value(&name).unwrap().body().unwrap();
        let mut failed_faces = Vec::new();
        for f in 0..body.faces().len() as datum_brep::Ix {
            if let Err(e) = datum_brep::face_mesh(body, f, true, body.chord()) {
                failed_faces.push((f, format!("{:?}", body.faces()[f as usize].surface), e.to_string()));
            }
        }
        assert!(failed_faces.is_empty(), "kerf={kerf} failed_faces={failed_faces:?}");
        tessellate_ok(body);
        assert!(session.flat_of(&name).is_ok(), "kerf={kerf} flat_of failed");
    }
}

#[test]
fn the_closed_circle_flange_follows_sketch_angle_and_length() {
    let mut session = Session::default();
    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sketch1", "op": "sketch",
                "sketch": {"circles": {"c1": {"center": "origin", "diameter": 100.0}}}
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let reply = session.execute("add", &json!({"name": "plate1", "op": "plate", "inputs": ["sketch1"], "thickness": 2.0})).unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let plate = session.value("plate1").unwrap().body().unwrap();
    let top = plate.faces().iter().position(|f| f.surface.plane().is_some_and(|p| p.normal.z > 0.5)).unwrap() as datum_brep::Ix;
    let edges: Vec<String> = plate
        .face_loops(top)
        .flat_map(|l| plate.loop_half_edges(l))
        .map(|h| format!("{:?}", plate.edges()[plate.half_edges()[h as usize].edge as usize].id))
        .collect();
    let n = edges.len();
    assert!(n >= 2);
    let vertex = plate
        .vertices()
        .iter()
        .find(|v| (v.point.x - 50.0).abs() < 1e-9 && v.point.y.abs() < 1e-9 && (v.point.z - 2.0).abs() < 1e-9)
        .map(|v| format!("{:?}", v.id))
        .unwrap();

    let reply = session.execute("add", &json!({"name": "group1", "op": "feature_group", "inputs": ["plate1"], "edges": edges})).unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let make_sketch = |angle_deg: f64, len: f64| {
        let (s, c) = libm::sincos(angle_deg.to_radians());
        json!({
            "name": "sketch2", "op": "sketch", "inputs": ["plate1"],
            "plane": {"origin": [0.0, 0.0, 0.0], "x_axis": [1.0, 0.0, 0.0], "normal": [0.0, -1.0, 0.0]},
            "project": {"v1": {"from": "plate1", "id": vertex, "at": [[50.0, 2.0]]}},
            "sketch": {
                "points": {"p1": [50.0 + len * c, 2.0 - len * s], "p2": [70.0, 2.0]},
                "lines": {"l1": {"from": "v1", "to": "p1"}, "l2": {"from": "v1", "to": "p2", "construction": true}},
                "constraints": [
                    {"type": "length", "line": "l1", "value": len},
                    {"type": "horizontal", "line": "l2"},
                    {"type": "angle", "lines": ["l1", "l2"], "degrees": angle_deg}
                ]
            }
        })
    };

    let reply = session.execute("add", &make_sketch(315.0, 20.0)).unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let reply = session
        .execute("add", &json!({"name": "flange1", "op": "flange", "path": true, "inputs": ["plate1", "group1", "sketch2"], "radius": 2.0}))
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let flange = session.value("flange1").unwrap().body().unwrap();
    assert_eq!(flange.shape(), (1, 0));
    assert_eq!(flange.faces().len(), 2 + 5 * n);
    assert_eq!(flange.faces().iter().filter(|f| matches!(f.surface, Surface::Plane(_))).count(), 2);
    assert_eq!(flange.faces().iter().filter(|f| matches!(f.surface, Surface::Torus(_))).count(), 2 * n);
    assert_eq!(flange.faces().iter().filter(|f| matches!(f.surface, Surface::Cone(_))).count(), 3 * n);
    tessellate_ok(flange);
    let volume = flange.volume();
    let hash_45 = flange.hash();

    // Unfold & DXF for 45° closed circle flange (K = 0.5 -> neutral radius 3.0).
    {
        use datum_ops::FlatPiece;
        use std::f64::consts::{FRAC_PI_4, FRAC_PI_8};

        let flat = session.flat_of("flange1").unwrap();
        assert!(flat.overlaps.is_empty());
        assert_eq!(flat.counts(), [0, 0, 1]);
        let [FlatPiece::Circle { radius: rim_r, .. }] = flat.pieces.as_slice() else { panic!("expected single circle") };
        assert!((rim_r - (50.0 + FRAC_PI_4 * 3.0 + 20.0)).abs() < 1e-9);
        assert_eq!(flat.bend_curves.len(), 1);
        let [FlatPiece::Circle { radius: bend_r, .. }] = flat.bend_curves.as_slice() else { panic!("expected single bend circle") };
        assert!((bend_r - (50.0 + 3.0 * libm::sin(FRAC_PI_8))).abs() < 1e-9);
        let dxf = flat.dxf();
        assert_eq!(dxf.matches("\nCIRCLE\n").count(), 2);
        assert_eq!(dxf.matches("\n  8\nBEND\n").count(), 1);

        session.execute("set_flat", &json!({"feature": "flange1", "k_factor": 0.75})).unwrap();
        let thicker = session.flat_of("flange1").unwrap();
        let [FlatPiece::Circle { radius: rim_r2, .. }] = thicker.pieces.as_slice() else { panic!("expected circle") };
        assert!((rim_r2 - (50.0 + FRAC_PI_4 * 3.5 + 20.0)).abs() < 1e-9);
        let [FlatPiece::Circle { radius: bend_r2, .. }] = thicker.bend_curves.as_slice() else { panic!("expected bend circle") };
        assert!((bend_r2 - (50.0 + 3.5 * libm::sin(FRAC_PI_8))).abs() < 1e-9);

        session.execute("set_flat", &json!({"feature": "flange1", "back": true})).unwrap();
        let back = session.flat_of("flange1").unwrap();
        assert!((back.size.x - thicker.size.x).abs() < 1e-9);
        assert!((back.size.y - thicker.size.y).abs() < 1e-9);
        let face = format!("{:?}", back.home.unwrap());
        session.execute("add", &json!({"name": "blank_tmp", "op": "unfold", "inputs": ["flange1"], "face": face, "k_factor": 0.75})).unwrap();
        assert_eq!(session.value("blank_tmp").unwrap().flat().unwrap().hash, back.hash);
        session.execute("remove", &json!({"name": "blank_tmp"})).unwrap();
    }

    // Flipping preserves volume and changes hash.
    session.execute("edit", &json!({"name": "flange1", "flip": true})).unwrap();
    let flipped = session.value("flange1").unwrap().body().unwrap();
    assert_eq!(flipped.shape(), (1, 0));
    assert!((flipped.volume() - volume).abs() < 1e-8 * volume);
    assert_ne!(flipped.hash(), hash_45);
    tessellate_ok(flipped);
    session.execute("edit", &json!({"name": "flange1", "flip": false})).unwrap();

    // Reversing edge order in group1 produces the exact same hash.
    let reversed: Vec<_> = edges.iter().rev().cloned().collect();
    session.execute("edit", &json!({"name": "group1", "edges": reversed})).unwrap();
    assert_eq!(session.value("flange1").unwrap().body().unwrap().hash(), hash_45);

    // 135° (inward) cone flange.
    let mut s_in = make_sketch(225.0, 20.0);
    s_in.as_object_mut().unwrap().remove("op");
    s_in.as_object_mut().unwrap().remove("inputs");
    session.execute("edit", &s_in).unwrap();
    let inward = session.value("flange1").unwrap().body().unwrap();
    assert_eq!(inward.shape(), (1, 0));
    assert_eq!(inward.faces().iter().filter(|f| matches!(f.surface, Surface::Cone(_))).count(), 3 * n);
    tessellate_ok(inward);

    // 90° (vertical) turns cones back into cylinders and tip planes.
    let mut s_90 = make_sketch(270.0, 20.0);
    s_90.as_object_mut().unwrap().remove("op");
    s_90.as_object_mut().unwrap().remove("inputs");
    session.execute("edit", &s_90).unwrap();
    let vertical = session.value("flange1").unwrap().body().unwrap();
    assert_eq!(vertical.shape(), (1, 0));
    assert_eq!(vertical.faces().iter().filter(|f| matches!(f.surface, Surface::Cone(_))).count(), 0);
    assert_eq!(vertical.faces().iter().filter(|f| matches!(f.surface, Surface::Cylinder(_))).count(), 2 * n);
    assert_eq!(vertical.faces().iter().filter(|f| matches!(f.surface, Surface::Plane(_))).count(), 2 + n);
    tessellate_ok(vertical);

    // Longer leg and larger radius increase volume.
    let mut s_long = make_sketch(315.0, 30.0);
    s_long.as_object_mut().unwrap().remove("op");
    s_long.as_object_mut().unwrap().remove("inputs");
    session.execute("edit", &s_long).unwrap();
    session.execute("edit", &json!({"name": "flange1", "radius": 3.0})).unwrap();
    let enlarged = session.value("flange1").unwrap().body().unwrap();
    assert_eq!(enlarged.shape(), (1, 0));
    assert!(enlarged.volume() > volume);
    tessellate_ok(enlarged);
}

#[test]
fn the_open_path_flange_supports_non_right_angles() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();
    session.execute("remove", &json!({"name": "blank1"})).unwrap();

    for (angle, p1) in [(45.0_f64, [200.0 + 14.1421356237, 2.0 + 14.1421356237]), (120.0_f64, [190.0, 2.0 + 17.3205080757])] {
        session
            .execute(
                "edit",
                &json!({
                    "name": "sketch3",
                    "sketch": {
                        "points": {"p1": p1, "p2": [220.0, 2.0]},
                        "lines": {"l1": {"from": "v1", "to": "p1"}, "l2": {"from": "v1", "to": "p2", "construction": true}},
                        "constraints": [
                            {"type": "length", "line": "l1", "value": 20.0},
                            {"type": "horizontal", "line": "l2"},
                            {"type": "angle", "lines": ["l2", "l1"], "degrees": angle}
                        ]
                    }
                }),
            )
            .unwrap();
        let flange = session.value("flange1").unwrap().body().unwrap();
        assert_eq!(flange.shape(), (1, 0));
        assert!(flange.faces().iter().any(|f| matches!(f.surface, Surface::Cone(_))));
        tessellate_ok(flange);

        let flat = session.flat_of("flange1").unwrap();
        assert!(flat.overlaps.is_empty());
        assert_eq!(flat.bend_curves.len(), 4);
        assert_eq!(flat.dxf().matches("\n  8\nBEND\n").count(), 4);
        let [origin, x, _, _] = flat.frame.unwrap();
        let straight_rim = flat
            .pieces
            .iter()
            .filter_map(|p| match p {
                datum_ops::FlatPiece::Line(a, b) if (a.x - b.x).abs() < 1e-9 => Some((origin + x * a.x).x),
                _ => None,
            })
            .fold(f64::NEG_INFINITY, f64::max);
        assert!((straight_rim - (200.0 + angle.to_radians() * 3.0 + 20.0)).abs() < 1e-9);
    }
}

#[test]
fn the_path_flange_rejects_non_tangent_closed_loops_and_in_plane_profiles() {
    let mut session = Session::default();
    session
        .execute(
            "add",
            &json!({
                "name": "sketch1", "op": "sketch",
                "sketch": {
                    "points": {"p1": [100.0, 0.0], "p2": [100.0, 100.0], "p3": [0.0, 100.0]},
                    "lines": {
                        "l1": {"from": "origin", "to": "p1"}, "l2": {"from": "p1", "to": "p2"},
                        "l3": {"from": "p2", "to": "p3"}, "l4": {"from": "p3", "to": "origin"}
                    }
                }
            }),
        )
        .unwrap();
    session.execute("add", &json!({"name": "plate1", "op": "plate", "inputs": ["sketch1"], "thickness": 2.0})).unwrap();
    let plate = session.value("plate1").unwrap().body().unwrap();
    let top = plate.faces().iter().position(|f| f.surface.plane().is_some_and(|p| p.normal.z > 0.5)).unwrap() as datum_brep::Ix;
    let rect_edges: Vec<String> = plate
        .face_loops(top)
        .flat_map(|l| plate.loop_half_edges(l))
        .map(|h| format!("{:?}", plate.edges()[plate.half_edges()[h as usize].edge as usize].id))
        .collect();
    session.execute("add", &json!({"name": "group1", "op": "feature_group", "inputs": ["plate1"], "edges": rect_edges})).unwrap();
    let reply = session
        .execute("add", &json!({"name": "flange1", "op": "flange", "path": true, "inputs": ["plate1", "group1"], "height": 10.0, "radius": 2.0}))
        .unwrap();
    assert_ne!(reply["failed"], json!([]));

    let mut session = Session::default();
    session
        .execute("add", &json!({"name": "sketch1", "op": "sketch", "sketch": {"circles": {"c1": {"center": "origin", "diameter": 100.0}}}}))
        .unwrap();
    session.execute("add", &json!({"name": "plate1", "op": "plate", "inputs": ["sketch1"], "thickness": 2.0})).unwrap();
    let plate = session.value("plate1").unwrap().body().unwrap();
    let top = plate.faces().iter().position(|f| f.surface.plane().is_some_and(|p| p.normal.z > 0.5)).unwrap() as datum_brep::Ix;
    let edges: Vec<String> = plate
        .face_loops(top)
        .flat_map(|l| plate.loop_half_edges(l))
        .map(|h| format!("{:?}", plate.edges()[plate.half_edges()[h as usize].edge as usize].id))
        .collect();
    let vertex = plate
        .vertices()
        .iter()
        .find(|v| (v.point.x - 50.0).abs() < 1e-9 && v.point.y.abs() < 1e-9 && (v.point.z - 2.0).abs() < 1e-9)
        .map(|v| format!("{:?}", v.id))
        .unwrap();
    session.execute("add", &json!({"name": "group1", "op": "feature_group", "inputs": ["plate1"], "edges": edges})).unwrap();
    session
        .execute(
            "add",
            &json!({
                "name": "sketch2", "op": "sketch", "inputs": ["plate1"],
                "plane": {"origin": [0.0, 0.0, 0.0], "x_axis": [1.0, 0.0, 0.0], "normal": [0.0, -1.0, 0.0]},
                "project": {"v1": {"from": "plate1", "id": vertex, "at": [[50.0, 2.0]]}},
                "sketch": {
                    "points": {"p1": [70.0, 2.0]},
                    "lines": {"l1": {"from": "v1", "to": "p1"}},
                    "constraints": [{"type": "fix", "point": "p1"}]
                }
            }),
        )
        .unwrap();
    let reply = session
        .execute("add", &json!({"name": "flange1", "op": "flange", "path": true, "inputs": ["plate1", "group1", "sketch2"], "radius": 2.0}))
        .unwrap();
    assert_ne!(reply["failed"], json!([]));
}

#[allow(clippy::unwrap_used)]
fn setup_closed_circle_flange(angle_deg: f64, len: f64) -> Session {
    let mut session = Session::default();
    let reply = session
        .execute("add", &json!({"name": "sketch1", "op": "sketch", "sketch": {"circles": {"c1": {"center": "origin", "diameter": 100.0}}}}))
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let reply = session.execute("add", &json!({"name": "plate1", "op": "plate", "inputs": ["sketch1"], "thickness": 2.0})).unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let plate = session.value("plate1").unwrap().body().unwrap();
    let top = plate.faces().iter().position(|f| f.surface.plane().is_some_and(|p| p.normal.z > 0.5)).unwrap() as datum_brep::Ix;
    let edges: Vec<String> = plate
        .face_loops(top)
        .flat_map(|l| plate.loop_half_edges(l))
        .map(|h| format!("{:?}", plate.edges()[plate.half_edges()[h as usize].edge as usize].id))
        .collect();
    let vertex = plate
        .vertices()
        .iter()
        .find(|v| (v.point.x - 50.0).abs() < 1e-9 && v.point.y.abs() < 1e-9 && (v.point.z - 2.0).abs() < 1e-9)
        .map(|v| format!("{:?}", v.id))
        .unwrap();

    let reply = session.execute("add", &json!({"name": "group1", "op": "feature_group", "inputs": ["plate1"], "edges": edges})).unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let (s, c) = libm::sincos(angle_deg.to_radians());
    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sketch2", "op": "sketch", "inputs": ["plate1"],
                "plane": {"origin": [0.0, 0.0, 0.0], "x_axis": [1.0, 0.0, 0.0], "normal": [0.0, -1.0, 0.0]},
                "project": {"v1": {"from": "plate1", "id": vertex, "at": [[50.0, 2.0]]}},
                "sketch": {
                    "points": {"p1": [50.0 + len * c, 2.0 - len * s], "p2": [70.0, 2.0]},
                    "lines": {"l1": {"from": "v1", "to": "p1"}, "l2": {"from": "v1", "to": "p2", "construction": true}},
                    "constraints": [
                        {"type": "length", "line": "l1", "value": len},
                        {"type": "horizontal", "line": "l2"},
                        {"type": "angle", "lines": ["l1", "l2"], "degrees": angle_deg}
                    ]
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let reply = session
        .execute("add", &json!({"name": "flange1", "op": "flange", "path": true, "inputs": ["plate1", "group1", "sketch2"], "radius": 2.0}))
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    session
}

#[test]
fn cuts_on_closed_conical_path_flange_update_3d_and_blank() {
    // 1. Hole strictly inside the planar panel.
    {
        let mut session = setup_closed_circle_flange(315.0, 20.0);
        let uncut = session.value("flange1").unwrap().body().unwrap().volume();
        add_flat_circle_cut(&mut session, "front", "cut_panel", datum_math::Vec3::new(0.0, 0.0, 2.0), 10.0);
        let body = session.value("cut_panel").unwrap().body().unwrap();
        assert_eq!(body.shape(), (1, 1));
        assert!(body.volume() < uncut);
        tessellate_ok(body);
        let flat = session.flat_of("cut_panel").unwrap();
        assert_eq!(flat.counts(), [0, 0, 2]);
        assert_eq!(flat.dxf().matches("\nCIRCLE\n").count(), 3);
    }

    // 2. Hole strictly inside the conical wall (Surface::Cone + Curve::Cubic).
    {
        let mut session = setup_closed_circle_flange(315.0, 20.0);
        let uncut = session.value("flange1").unwrap().body().unwrap().volume();
        add_flat_circle_cut(&mut session, "front", "cut_cone", datum_math::Vec3::new(0.0, 62.0, 2.0), 6.0);
        let body = session.value("cut_cone").unwrap().body().unwrap();
        assert_eq!(body.shape(), (1, 1));
        assert!(body.volume() < uncut);
        tessellate_ok(body);
        let flat = session.flat_of("cut_cone").unwrap();
        assert_eq!(flat.counts(), [0, 0, 2]);
        assert_eq!(flat.dxf().matches("\nCIRCLE\n").count(), 3);
    }

    // 3. Hole spanning Panel <-> Torus Bend <-> Conical Wall, plus K-factor, back, angle, length, and flip updates.
    {
        let mut session = setup_closed_circle_flange(315.0, 20.0);
        let uncut = session.value("flange1").unwrap().body().unwrap().volume();
        add_flat_circle_cut(&mut session, "front", "cut_span", datum_math::Vec3::new(0.0, 51.2, 2.0), 6.0);
        let body = session.value("cut_span").unwrap().body().unwrap();
        assert_eq!(body.shape(), (1, 1));
        assert!(body.volume() < uncut);
        tessellate_ok(body);
        let flat = session.flat_of("cut_span").unwrap();
        assert_eq!(flat.counts(), [0, 0, 2]);
        assert_eq!(flat.dxf().matches("\nCIRCLE\n").count(), 3);

        session.execute("set_flat", &json!({"feature": "flange1", "k_factor": 0.75})).unwrap();
        let k_body = session.value("cut_span").unwrap().body().unwrap();
        assert_eq!(k_body.shape(), (1, 1));
        tessellate_ok(k_body);
        assert_eq!(session.flat_of("cut_span").unwrap().counts(), [0, 0, 2]);

        let mut back_session = setup_closed_circle_flange(315.0, 20.0);
        back_session.execute("set_flat", &json!({"feature": "flange1", "back": true})).unwrap();
        add_flat_circle_cut(&mut back_session, "back", "cut_back", datum_math::Vec3::new(0.0, 51.2, 2.0), 6.0);
        let back_body = back_session.value("cut_back").unwrap().body().unwrap();
        assert_eq!(back_body.shape(), (1, 1));
        tessellate_ok(back_body);

        for (angle_deg, len) in [(225.0_f64, 20.0), (270.0_f64, 20.0), (315.0_f64, 25.0)] {
            let (s, c) = libm::sincos(angle_deg.to_radians());
            let reply = session
                .execute(
                    "edit",
                    &json!({
                        "name": "sketch2",
                        "sketch": {
                            "points": {"p1": [50.0 + len * c, 2.0 - len * s], "p2": [70.0, 2.0]},
                            "lines": {"l1": {"from": "v1", "to": "p1"}, "l2": {"from": "v1", "to": "p2", "construction": true}},
                            "constraints": [
                                {"type": "length", "line": "l1", "value": len},
                                {"type": "horizontal", "line": "l2"},
                                {"type": "angle", "lines": ["l1", "l2"], "degrees": angle_deg}
                            ]
                        }
                    }),
                )
                .unwrap();
            assert_eq!(reply["failed"], json!([]), "{reply}");
            let edited = session.value("cut_span").unwrap().body().unwrap();
            assert_eq!(edited.shape(), (1, 1));
            tessellate_ok(edited);
        }

        session.execute("edit", &json!({"name": "flange1", "flip": true})).unwrap();
        let flipped = session.value("cut_span").unwrap().body().unwrap();
        assert_eq!(flipped.shape(), (1, 1));
        tessellate_ok(flipped);
    }

    // 4. Hole crossing the closed wrap-around station seam at (50 + allowance, 0).
    {
        let mut session = setup_closed_circle_flange(315.0, 20.0);
        let allowance = std::f64::consts::FRAC_PI_4 * 3.0;
        add_flat_circle_cut(&mut session, "front", "cut_seam", datum_math::Vec3::new(50.0 + allowance, 0.0, 2.0), 6.0);
        let body = session.value("cut_seam").unwrap().body().unwrap();
        assert_eq!(body.shape(), (1, 1));
        tessellate_ok(body);
        let flat = session.flat_of("cut_seam").unwrap();
        assert_eq!(flat.counts(), [0, 0, 2]);
    }

    // 5. Outer rectangular notches across Panel -> Torus Bend -> Conical Wall -> Conical Tip Rim.
    for (name, p1, p2, p3, p4) in
        [("notch_mid", [-5.0, 48.0], [5.0, 48.0], [5.0, 76.0], [-5.0, 76.0]), ("notch_seam", [48.0, -4.0], [76.0, -4.0], [76.0, 4.0], [48.0, 4.0])]
    {
        let mut session = setup_closed_circle_flange(315.0, 20.0);
        let flat = session.flat_of("flange1").unwrap();
        let [o, x, y, _] = flat.frame.unwrap();
        let to_sketch = |pt: [f64; 2]| {
            let d = datum_math::Vec3::new(pt[0], pt[1], 2.0) - o;
            [d.dot(x), d.dot(y)]
        };
        let reply = session
            .execute(
                "add",
                &json!({
                    "name": "notch_sketch", "op": "sketch", "inputs": ["flange1"], "flat": "front", "k_factor": 0.5,
                    "sketch": {
                        "points": {
                            "p1": to_sketch(p1),
                            "p2": to_sketch(p2),
                            "p3": to_sketch(p3),
                            "p4": to_sketch(p4)
                        },
                        "lines": {
                            "l1": {"from": "p1", "to": "p2"},
                            "l2": {"from": "p2", "to": "p3"},
                            "l3": {"from": "p3", "to": "p4"},
                            "l4": {"from": "p4", "to": "p1"}
                        },
                        "constraints": [
                            {"type": "fix", "point": "p1"},
                            {"type": "fix", "point": "p2"},
                            {"type": "fix", "point": "p3"},
                            {"type": "fix", "point": "p4"}
                        ]
                    }
                }),
            )
            .unwrap();
        assert_eq!(reply["failed"], json!([]), "{name}: {reply}");
        let reply = session
            .execute(
                "add",
                &json!({
                    "name": name, "op": "extrude", "inputs": ["flange1", "notch_sketch"],
                    "mode": "cut", "through": true, "wall": true
                }),
            )
            .unwrap();
        assert_eq!(reply["failed"], json!([]), "{name}: {reply}");
        let body = session.value(name).unwrap().body().unwrap();
        assert_eq!(body.shape(), (1, 0), "{name}");
        tessellate_ok(body);
        let cut_flat = session.flat_of(name).unwrap();
        assert_eq!(cut_flat.counts()[2], 0, "{name}");
        assert_eq!(cut_flat.dxf().matches("\n  8\nBEND\n").count(), 1, "{name}");
    }

    // 6. Open-chain line cut with kerf across the conical flange rim.
    {
        let mut session = setup_closed_circle_flange(315.0, 20.0);
        add_flat_line_cut(&mut session, "flange1", [0.0, 48.0], [0.0, 75.0], 1.0);
        let body = session.value("line_cut").unwrap().body().unwrap();
        assert_eq!(body.shape(), (1, 0));
        tessellate_ok(body);
        let cut_flat = session.flat_of("line_cut").unwrap();
        assert_eq!(cut_flat.counts()[2], 0);
    }
}

#[test]
fn cuts_on_open_non_right_angle_path_flange_update_3d_and_blank() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
    let (cx, cy, r_base) = (71.41011636407126_f64, 164.86084820556852_f64, 200.0 - 71.41011636407126_f64);
    let inv_s2 = std::f64::consts::FRAC_1_SQRT_2;

    for (angle, p1, straight_x, torus_off, hole_d) in
        [(45.0_f64, [200.0 + 14.1421356237, 2.0 + 14.1421356237], 201.2, 1.2, 6.0), (120.0_f64, [190.0, 2.0 + 17.3205080757], 203.0, 3.0, 10.0)]
    {
        let mut session = Session::default();
        session.execute("open", &json!({"path": path})).unwrap();
        session.execute("remove", &json!({"name": "blank1"})).unwrap();
        session
            .execute(
                "edit",
                &json!({
                    "name": "sketch3",
                    "sketch": {
                        "points": {"p1": p1, "p2": [220.0, 2.0]},
                        "lines": {"l1": {"from": "v1", "to": "p1"}, "l2": {"from": "v1", "to": "p2", "construction": true}},
                        "constraints": [
                            {"type": "length", "line": "l1", "value": 20.0},
                            {"type": "horizontal", "line": "l2"},
                            {"type": "angle", "lines": ["l2", "l1"], "degrees": angle}
                        ]
                    }
                }),
            )
            .unwrap();
        let uncut = session.value("flange1").unwrap().body().unwrap().volume();

        // 1. Hole spanning Panel <-> Cylindrical Bend <-> Inclined Planar Wall.
        add_flat_circle_cut(&mut session, "front", "cut_straight", datum_math::Vec3::new(straight_x, 80.0, 2.0), hole_d);
        let body = session.value("cut_straight").unwrap().body().unwrap();
        assert_eq!(body.shape(), (1, 1), "angle={angle}");
        assert!(body.volume() < uncut, "angle={angle}");
        tessellate_ok(body);
        let flat = session.flat_of("cut_straight").unwrap();
        assert_eq!(flat.counts()[2], 1, "angle={angle}");
        assert_eq!(flat.dxf().matches("\nCIRCLE\n").count(), 1, "angle={angle}");

        // 2. Hole spanning Panel <-> Torus Bend <-> Conical Wall.
        let mid_r = r_base + torus_off;
        let torus_pt = datum_math::Vec3::new(cx + mid_r * inv_s2, cy + mid_r * inv_s2, 2.0);
        add_flat_circle_cut(&mut session, "front", "cut_torus", torus_pt, hole_d);
        let t_body = session.value("cut_torus").unwrap().body().unwrap();
        assert_eq!(t_body.shape(), (1, 1), "angle={angle}");
        assert!(t_body.volume() < uncut, "angle={angle}");
        tessellate_ok(t_body);
        let t_flat = session.flat_of("cut_torus").unwrap();
        assert_eq!(t_flat.counts()[2], 1, "angle={angle}");

        session.execute("set_flat", &json!({"feature": "flange1", "k_factor": 0.75})).unwrap();
        let k_body = session.value("cut_torus").unwrap().body().unwrap();
        assert_eq!(k_body.shape(), (1, 1), "angle={angle}");
        tessellate_ok(k_body);

        // 3. Outer notch across Torus Bend -> Conical Wall -> Conical Tip Rim.
        let base_flat = session.flat_of("flange1").unwrap();
        let [o, x, y, _] = base_flat.frame.unwrap();
        let to_sketch = |px: f64, py: f64| {
            let d = datum_math::Vec3::new(px, py, 2.0) - o;
            [d.dot(x), d.dot(y)]
        };
        let reply = session
            .execute(
                "add",
                &json!({
                    "name": "notch_sketch", "op": "sketch", "inputs": ["flange1"], "flat": "front", "k_factor": 0.75,
                    "sketch": {
                        "points": {
                            "p1": to_sketch(170.0, 240.0),
                            "p2": to_sketch(210.0, 240.0),
                            "p3": to_sketch(210.0, 275.0),
                            "p4": to_sketch(170.0, 275.0)
                        },
                        "lines": {
                            "l1": {"from": "p1", "to": "p2"},
                            "l2": {"from": "p2", "to": "p3"},
                            "l3": {"from": "p3", "to": "p4"},
                            "l4": {"from": "p4", "to": "p1"}
                        },
                        "constraints": [
                            {"type": "fix", "point": "p1"},
                            {"type": "fix", "point": "p2"},
                            {"type": "fix", "point": "p3"},
                            {"type": "fix", "point": "p4"}
                        ]
                    }
                }),
            )
            .unwrap();
        assert_eq!(reply["failed"], json!([]), "angle={angle}: {reply}");
        let reply = session
            .execute(
                "add",
                &json!({
                    "name": "notch_cone", "op": "extrude", "inputs": ["flange1", "notch_sketch"],
                    "mode": "cut", "through": true, "wall": true
                }),
            )
            .unwrap();
        assert_eq!(reply["failed"], json!([]), "angle={angle}: {reply}");
        let n_body = session.value("notch_cone").unwrap().body().unwrap();
        assert_eq!(n_body.shape(), (1, 0), "angle={angle}");
        assert!(n_body.volume() < uncut, "angle={angle}");
        tessellate_ok(n_body);
        assert!(session.flat_of("notch_cone").is_ok(), "angle={angle}");
    }
}

#[test]
fn the_joggle_profile_builds_unfolds_and_preserves_step_across_radii() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();
    session.execute("remove", &json!({"name": "blank1"})).unwrap();
    session.execute("remove", &json!({"name": "flange1"})).unwrap();

    // Add sketch2 matching test20.json: 3 mm drop, 30 mm clean shelf back to e1.start (x = 200.0).
    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sketch2", "op": "sketch", "inputs": ["plate1"],
                "face": "15328460b412043b68eb6f924ea83939",
                "project": {"e1": {"at": [[200.0, 2.0], [0.0, 2.0]], "from": "plate1", "id": "bf814cb83a0c09f5e6955c6289311e3a"}},
                "sketch": {
                    "points": {
                        "p1": [170.0, 2.0],
                        "p2": [170.0, -1.0],
                        "p3": [200.0, -1.0]
                    },
                    "lines": {
                        "l1": {"from": "p1", "to": "p2"},
                        "l2": {"from": "p2", "to": "p3"}
                    },
                    "constraints": [
                        {"type": "on", "curve": "e1", "point": "p1"},
                        {"type": "vertical", "line": "l1"},
                        {"type": "vertical", "points": ["e1.start", "p3"]},
                        {"type": "horizontal", "line": "l2"},
                        {"type": "length", "line": "l1", "value": 3.0},
                        {"type": "length", "line": "l2", "value": 30.0}
                    ]
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let reply = session
        .execute("add", &json!({"name": "flange1", "op": "flange", "path": true, "inputs": ["plate1", "group1", "sketch2"], "radius": 2.0}))
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let body = session.value("flange1").unwrap().body().unwrap();
    assert_eq!(body.shape(), (1, 0));
    assert_eq!(body.faces().iter().filter(|f| matches!(f.surface, Surface::Torus(_))).count(), 16);
    assert!(body.faces().iter().any(|f| matches!(f.surface, Surface::Cylinder(_))));
    tessellate_ok(body);
    let hash_r2 = body.hash();

    // Verify 3.0 mm drop and 30.0 mm clean shelf width across radii:
    // r=1.0 (Q inside Bend 1), r=2.0, r=3.0 (Q inside Bend 2), r=0.2 (d > 2R + t, 90° bends + web).
    for r in [1.0_f64, 3.0, 0.2, 2.0] {
        session.execute("edit", &json!({"name": "flange1", "radius": r})).unwrap();
        let b = session.value("flange1").unwrap().body().unwrap();
        assert_eq!(b.shape(), (1, 0), "radius={r}");
        tessellate_ok(b);
        // Clean shelf top plane at z = -1.0 (3.0 mm below top sheet face z = 2.0) and x in [170.0, 200.0].
        let xs: Vec<f64> = b
            .faces()
            .iter()
            .enumerate()
            .filter(|(_, f)| matches!(f.surface, Surface::Plane(p) if (p.normal.z - 1.0).abs() < 1e-9 && (p.origin.z - (-1.0)).abs() < 1e-9))
            .flat_map(|(ix, _)| b.face_loops(ix as datum_brep::Ix).flat_map(|l| b.loop_points(l)))
            .filter(|p| p.y.abs() < 1e-6)
            .map(|p| p.x)
            .collect();
        let min_x = xs.iter().copied().fold(f64::INFINITY, f64::min);
        let max_x = xs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        assert!((min_x - 170.0).abs() < 1e-9, "radius={r} min_x={min_x}");
        assert!((max_x - 200.0).abs() < 1e-9, "radius={r} max_x={max_x}");
    }
    assert_eq!(session.value("flange1").unwrap().body().unwrap().hash(), hash_r2);

    // Unfold & DXF at R = 2.0, K = 0.5.
    {
        use datum_ops::FlatPiece;
        use std::f64::consts::FRAC_PI_3;

        let flat = session.flat_of("flange1").unwrap();
        assert!(flat.overlaps.is_empty());
        assert_eq!(flat.bend_curves.len(), 8);
        assert_eq!(flat.dxf().matches("\n  8\nBEND\n").count(), 8);

        // Two distinct radii on arc a1 for Bend 1 vs Bend 2.
        let arc_radii: Vec<f64> = flat
            .bend_curves
            .iter()
            .filter_map(|p| match p {
                FlatPiece::Arc { radius, .. } => Some(*radius),
                _ => None,
            })
            .collect();
        assert_eq!(arc_radii.len(), 6);
        assert!((arc_radii[0] - arc_radii[3]).abs() > 1.0);

        let [origin, x, _, _] = flat.frame.unwrap();
        let straight_rim = flat
            .pieces
            .iter()
            .filter_map(|p| match p {
                FlatPiece::Line(a, b) if (a.x - b.x).abs() < 1e-9 => Some((origin + x * a.x).x),
                _ => None,
            })
            .fold(f64::NEG_INFINITY, f64::max);
        let expected_rim = 200.0 + (2.0 * FRAC_PI_3 * 3.0 - 6.0 * libm::sin(FRAC_PI_3));
        assert!((straight_rim - expected_rim).abs() < 1e-9, "rim={straight_rim} expected={expected_rim}");

        let hash_flat = flat.hash;
        session.execute("set_flat", &json!({"feature": "flange1", "k_factor": 0.75})).unwrap();
        let thicker = session.flat_of("flange1").unwrap();
        assert_ne!(thicker.hash, hash_flat);

        session.execute("set_flat", &json!({"feature": "flange1", "back": true})).unwrap();
        let back = session.flat_of("flange1").unwrap();
        assert!((back.size.x - thicker.size.x).abs() < 1e-9);
        assert!((back.size.y - thicker.size.y).abs() < 1e-9);
    }
}

#[test]
fn closed_contour_joggle_and_outward_multi_segment_flange() {
    // 1. Closed circular contour with 3 mm drop / 15 mm inward joggle.
    {
        let mut session = Session::default();
        session
            .execute("add", &json!({"name": "sketch1", "op": "sketch", "sketch": {"circles": {"c1": {"center": "origin", "diameter": 100.0}}}}))
            .unwrap();
        session.execute("add", &json!({"name": "plate1", "op": "plate", "inputs": ["sketch1"], "thickness": 2.0})).unwrap();
        let plate = session.value("plate1").unwrap().body().unwrap();
        let top = plate.faces().iter().position(|f| f.surface.plane().is_some_and(|p| p.normal.z > 0.5)).unwrap() as datum_brep::Ix;
        let edges: Vec<String> = plate
            .face_loops(top)
            .flat_map(|l| plate.loop_half_edges(l))
            .map(|h| format!("{:?}", plate.edges()[plate.half_edges()[h as usize].edge as usize].id))
            .collect();
        let vertex = plate
            .vertices()
            .iter()
            .find(|v| (v.point.x - 50.0).abs() < 1e-9 && v.point.y.abs() < 1e-9 && (v.point.z - 2.0).abs() < 1e-9)
            .map(|v| format!("{:?}", v.id))
            .unwrap();
        session.execute("add", &json!({"name": "group1", "op": "feature_group", "inputs": ["plate1"], "edges": edges})).unwrap();
        let reply = session
            .execute(
                "add",
                &json!({
                    "name": "sketch2", "op": "sketch", "inputs": ["plate1"],
                    "plane": {"origin": [0.0, 0.0, 0.0], "x_axis": [1.0, 0.0, 0.0], "normal": [0.0, -1.0, 0.0]},
                    "project": {"v1": {"from": "plate1", "id": vertex, "at": [[50.0, 2.0]]}},
                    "sketch": {
                        "points": {"p1": [35.0, 2.0], "p2": [35.0, -1.0], "p3": [50.0, -1.0]},
                        "lines": {"l1": {"from": "p1", "to": "p2"}, "l2": {"from": "p2", "to": "p3"}},
                        "constraints": [
                            {"type": "fix", "point": "p1"},
                            {"type": "fix", "point": "p2"},
                            {"type": "fix", "point": "p3"}
                        ]
                    }
                }),
            )
            .unwrap();
        assert_eq!(reply["failed"], json!([]), "{reply}");
        let reply = session
            .execute("add", &json!({"name": "flange1", "op": "flange", "path": true, "inputs": ["plate1", "group1", "sketch2"], "radius": 2.0}))
            .unwrap();
        assert_eq!(reply["failed"], json!([]), "{reply}");
        let body = session.value("flange1").unwrap().body().unwrap();
        assert_eq!(body.shape(), (1, 0));
        tessellate_ok(body);
        let flat = session.flat_of("flange1").unwrap();
        assert_eq!(flat.counts(), [0, 0, 1]);
        assert_eq!(flat.bend_curves.len(), 2);
        assert_eq!(flat.dxf().matches("\n  8\nBEND\n").count(), 2);
    }

    // 2. Outward 2-segment L-profile starting at (200, 0, 2) on path-flange.json.
    {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
        let mut session = Session::default();
        session.execute("open", &json!({"path": path})).unwrap();
        session.execute("remove", &json!({"name": "blank1"})).unwrap();
        session.execute("remove", &json!({"name": "flange1"})).unwrap();
        let reply = session
            .execute(
                "add",
                &json!({
                    "name": "sketch_l", "op": "sketch", "inputs": ["plate1"],
                    "face": "15328460b412043b68eb6f924ea83939",
                    "project": {"v1": {"at": [[200.0, 2.0]], "from": "plate1", "id": "0b1181f4b9e1cff3cb29ed7ecee17fda"}},
                    "sketch": {
                        "points": {"p1": [200.0, 14.0], "p2": [215.0, 14.0]},
                        "lines": {"l1": {"from": "v1", "to": "p1"}, "l2": {"from": "p1", "to": "p2"}},
                        "constraints": [{"type": "fix", "point": "p1"}, {"type": "fix", "point": "p2"}]
                    }
                }),
            )
            .unwrap();
        assert_eq!(reply["failed"], json!([]), "{reply}");
        let reply = session
            .execute("add", &json!({"name": "flange1", "op": "flange", "path": true, "inputs": ["plate1", "group1", "sketch_l"], "radius": 2.0}))
            .unwrap();
        assert_eq!(reply["failed"], json!([]), "{reply}");
        let body = session.value("flange1").unwrap().body().unwrap();
        assert_eq!(body.shape(), (1, 0));
        tessellate_ok(body);
        let flat = session.flat_of("flange1").unwrap();
        assert_eq!(flat.bend_curves.len(), 8);
    }
}

#[test]
fn stamped_circular_groove_builds_unfolds_and_preserves_dimensions() {
    let mut session = Session::default();
    session
        .execute("add", &json!({"name": "sketch1", "op": "sketch", "sketch": {"circles": {"c1": {"center": "origin", "diameter": 100.0}}}}))
        .unwrap();
    session.execute("add", &json!({"name": "plate1", "op": "plate", "inputs": ["sketch1"], "thickness": 2.0})).unwrap();

    let plate = session.value("plate1").unwrap().body().unwrap();
    let top = plate.faces().iter().position(|f| f.surface.plane().is_some_and(|p| p.normal.z > 0.5)).unwrap() as datum_brep::Ix;
    let edges: Vec<String> = plate
        .face_loops(top)
        .flat_map(|l| plate.loop_half_edges(l))
        .map(|h| format!("{:?}", plate.edges()[plate.half_edges()[h as usize].edge as usize].id))
        .collect();
    let vertex = plate
        .vertices()
        .iter()
        .find(|v| (v.point.x - 50.0).abs() < 1e-9 && v.point.y.abs() < 1e-9 && (v.point.z - 2.0).abs() < 1e-9)
        .map(|v| format!("{:?}", v.id))
        .unwrap();
    session.execute("add", &json!({"name": "group1", "op": "feature_group", "inputs": ["plate1"], "edges": edges})).unwrap();

    // Exact test22.json sketch2: v1(50,2) -> p1(40,2) -> p2(40,-1) -> p3(25,-1) -> p4(25,2).
    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sketch2", "op": "sketch", "inputs": ["plate1"],
                "plane": {"origin": [0.0, 0.0, 0.0], "x_axis": [1.0, 0.0, 0.0], "normal": [0.0, -1.0, 0.0]},
                "project": {"v1": {"from": "plate1", "id": vertex, "at": [[50.0, 2.0]]}},
                "sketch": {
                    "points": {
                        "p1": [40.0, 2.0],
                        "p2": [40.0, -1.0],
                        "p3": [25.0, -1.0],
                        "p4": [25.0, 2.0]
                    },
                    "lines": {
                        "l1": {"from": "v1", "to": "p1"},
                        "l2": {"from": "p1", "to": "p2"},
                        "l3": {"from": "p2", "to": "p3"},
                        "l4": {"from": "p3", "to": "p4"}
                    },
                    "constraints": [
                        {"type": "length", "line": "l1", "value": 10.0},
                        {"type": "horizontal", "line": "l1"},
                        {"type": "length", "line": "l2", "value": 3.0},
                        {"type": "vertical", "line": "l2"},
                        {"type": "length", "line": "l3", "value": 15.0},
                        {"type": "horizontal", "line": "l3"},
                        {"type": "horizontal", "points": ["p1", "p4"]},
                        {"type": "vertical", "line": "l4"}
                    ]
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let reply = session
        .execute("add", &json!({"name": "flange1", "op": "flange", "path": true, "inputs": ["plate1", "group1", "sketch2"], "radius": 2.0}))
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    for r in [2.0_f64, 0.2] {
        session.execute("edit", &json!({"name": "flange1", "radius": r})).unwrap();
        let body = session.value("flange1").unwrap().body().unwrap();
        assert_eq!(body.shape(), (1, 0), "radius={r}");
        tessellate_ok(body);

        // Groove bottom at z = -1.0 has radial span [25.0, 40.0] (15 mm).
        let groove_bot = body
            .faces()
            .iter()
            .position(|f| matches!(f.surface, Surface::Plane(p) if (p.normal.z - 1.0).abs() < 1e-9 && (p.origin.z - (-1.0)).abs() < 1e-9))
            .expect("groove bottom plane at z = -1.0");
        let radii: Vec<f64> =
            body.face_loops(groove_bot as datum_brep::Ix).flat_map(|l| body.loop_points(l)).map(|p| libm::hypot(p.x, p.y)).collect();
        let min_r = radii.iter().copied().fold(f64::INFINITY, f64::min);
        let max_r = radii.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        assert!((max_r - min_r - 15.0).abs() < 1e-9, "radius={r} min_r={min_r} max_r={max_r}");
        assert!(max_r < 40.0, "radius={r} max_r={max_r}");
    }

    session.execute("edit", &json!({"name": "flange1", "radius": 2.0})).unwrap();
    {
        use datum_ops::FlatPiece;
        use std::f64::consts::FRAC_PI_3;

        let flat = session.flat_of("flange1").unwrap();
        assert!(flat.overlaps.is_empty());
        assert_eq!(flat.counts(), [0, 0, 1]);
        assert_eq!(flat.bend_curves.len(), 4);
        assert_eq!(flat.dxf().matches("\nCIRCLE\n").count(), 5);
        assert_eq!(flat.dxf().matches("\n  8\nBEND\n").count(), 4);

        let [FlatPiece::Circle { radius: rim_r, .. }] = flat.pieces.as_slice() else { panic!("expected single circle") };
        let expected_rim = 50.0 + 4.0 * FRAC_PI_3 * 3.0 - 2.0 * 6.0 * libm::sin(FRAC_PI_3);
        assert!((rim_r - expected_rim).abs() < 1e-9, "rim_r={rim_r} expected={expected_rim}");

        let mut bend_radii: Vec<f64> = flat
            .bend_curves
            .iter()
            .filter_map(|p| match p {
                FlatPiece::Circle { radius, .. } => Some(*radius),
                _ => None,
            })
            .collect();
        assert_eq!(bend_radii.len(), 4);
        bend_radii.sort_by(f64::total_cmp);
        assert!(bend_radii.windows(2).all(|w| w[1] - w[0] > 1.0));

        let hash_05 = flat.hash;
        session.execute("set_flat", &json!({"feature": "flange1", "k_factor": 0.75})).unwrap();
        let flat_075 = session.flat_of("flange1").unwrap();
        assert_ne!(flat_075.hash, hash_05);

        session.execute("set_flat", &json!({"feature": "flange1", "back": true})).unwrap();
        let back = session.flat_of("flange1").unwrap();
        assert!((back.size.x - flat_075.size.x).abs() < 1e-9);
        assert!((back.size.y - flat_075.size.y).abs() < 1e-9);
    }
}

#[test]
fn cuts_on_stamped_groove_and_joggle_update_3d_and_blank() {
    // 1. Exact test22.json sketch3 (K=0.44, circle D=20 cutting groove, bends, shelf, and outer rim).
    {
        let mut session = Session::default();
        session
            .execute("add", &json!({"name": "sketch1", "op": "sketch", "sketch": {"circles": {"c1": {"center": "origin", "diameter": 100.0}}}}))
            .unwrap();
        session.execute("add", &json!({"name": "plate1", "op": "plate", "inputs": ["sketch1"], "thickness": 2.0})).unwrap();
        let plate = session.value("plate1").unwrap().body().unwrap();
        let top = plate.faces().iter().position(|f| f.surface.plane().is_some_and(|p| p.normal.z > 0.5)).unwrap() as datum_brep::Ix;
        let edges: Vec<String> = plate
            .face_loops(top)
            .flat_map(|l| plate.loop_half_edges(l))
            .map(|h| format!("{:?}", plate.edges()[plate.half_edges()[h as usize].edge as usize].id))
            .collect();
        let vertex = plate
            .vertices()
            .iter()
            .find(|v| (v.point.x - 50.0).abs() < 1e-9 && v.point.y.abs() < 1e-9 && (v.point.z - 2.0).abs() < 1e-9)
            .map(|v| format!("{:?}", v.id))
            .unwrap();
        session.execute("add", &json!({"name": "group1", "op": "feature_group", "inputs": ["plate1"], "edges": edges})).unwrap();
        session
            .execute(
                "add",
                &json!({
                    "name": "sketch2", "op": "sketch", "inputs": ["plate1"],
                    "plane": {"origin": [0.0, 0.0, 0.0], "x_axis": [1.0, 0.0, 0.0], "normal": [0.0, -1.0, 0.0]},
                    "project": {"v1": {"from": "plate1", "id": vertex, "at": [[50.0, 2.0]]}},
                    "sketch": {
                        "points": {"p1": [40.0, 2.0], "p2": [40.0, -1.0], "p3": [25.0, -1.0], "p4": [25.0, 2.0]},
                        "lines": {"l1": {"from": "v1", "to": "p1"}, "l2": {"from": "p1", "to": "p2"}, "l3": {"from": "p2", "to": "p3"}, "l4": {"from": "p3", "to": "p4"}},
                        "constraints": [
                            {"type": "length", "line": "l1", "value": 10.0}, {"type": "horizontal", "line": "l1"},
                            {"type": "length", "line": "l2", "value": 3.0}, {"type": "vertical", "line": "l2"},
                            {"type": "length", "line": "l3", "value": 15.0}, {"type": "horizontal", "line": "l3"},
                            {"type": "horizontal", "points": ["p1", "p4"]}, {"type": "vertical", "line": "l4"}
                        ]
                    }
                }),
            )
            .unwrap();
        session
            .execute("add", &json!({"name": "flange1", "op": "flange", "path": true, "inputs": ["plate1", "group1", "sketch2"], "radius": 2.0}))
            .unwrap();

        let reply = session
            .execute(
                "add",
                &json!({
                    "name": "sketch3", "op": "sketch", "inputs": ["flange1"], "flat": "front", "k_factor": 0.44,
                    "sketch": {
                        "points": {"p1": [32.78546917173986, 89.89511127845385]},
                        "circles": {"c1": {"center": "p1", "diameter": 20.0}},
                        "constraints": [{"type": "fix", "point": "p1"}]
                    }
                }),
            )
            .unwrap();
        assert_eq!(reply["failed"], json!([]), "{reply}");

        let reply = session
            .execute(
                "add",
                &json!({"name": "extrude1", "op": "extrude", "inputs": ["flange1", "sketch3"], "mode": "cut", "through": true, "wall": true}),
            )
            .unwrap();
        assert_eq!(reply["failed"], json!([]), "{reply}");
        let body = session.value("extrude1").unwrap().body().unwrap();
        assert_eq!(body.shape(), (1, 0));
        tessellate_ok(body);
        let flat = session.flat_of("extrude1").unwrap();
        assert_eq!(flat.counts()[2], 0);
        assert_eq!(flat.dxf().matches("\n  8\nBEND\n").count(), 4);

        // 2. Interior hole spanning Panel <-> Bend 1 <-> Bend 2 <-> groove bottom, plus K-factor & back.
        add_flat_circle_cut(&mut session, "front", "cut_inner", datum_math::Vec3::new(0.0, 19.5, 2.0), 8.0);
        let inner_body = session.value("cut_inner").unwrap().body().unwrap();
        assert_eq!(inner_body.shape(), (1, 1));
        tessellate_ok(inner_body);
        assert_eq!(session.flat_of("cut_inner").unwrap().counts()[2], 2);

        session.execute("set_flat", &json!({"feature": "flange1", "k_factor": 0.75})).unwrap();
        let k_body = session.value("cut_inner").unwrap().body().unwrap();
        assert_eq!(k_body.shape(), (1, 1));
        tessellate_ok(k_body);

        // 3. Hole strictly inside the central flat Panel.
        add_flat_circle_cut(&mut session, "front", "cut_panel", datum_math::Vec3::new(0.0, 0.0, 2.0), 10.0);
        let panel_body = session.value("cut_panel").unwrap().body().unwrap();
        assert_eq!(panel_body.shape(), (1, 1));
        tessellate_ok(panel_body);
    }

    // 4. Hole crossing the joggle bends and shelf on test20.json sketch2.
    {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/path-flange.json");
        let mut session = Session::default();
        session.execute("open", &json!({"path": path})).unwrap();
        session.execute("remove", &json!({"name": "blank1"})).unwrap();
        session.execute("remove", &json!({"name": "flange1"})).unwrap();
        session
            .execute(
                "add",
                &json!({
                    "name": "sketch2", "op": "sketch", "inputs": ["plate1"],
                    "face": "15328460b412043b68eb6f924ea83939",
                    "project": {"e1": {"at": [[200.0, 2.0], [0.0, 2.0]], "from": "plate1", "id": "bf814cb83a0c09f5e6955c6289311e3a"}},
                    "sketch": {
                        "points": {"p1": [170.0, 2.0], "p2": [170.0, -1.0], "p3": [200.0, -1.0]},
                        "lines": {"l1": {"from": "p1", "to": "p2"}, "l2": {"from": "p2", "to": "p3"}},
                        "constraints": [
                            {"type": "on", "curve": "e1", "point": "p1"},
                            {"type": "vertical", "line": "l1"},
                            {"type": "vertical", "points": ["e1.start", "p3"]},
                            {"type": "horizontal", "line": "l2"},
                            {"type": "length", "line": "l1", "value": 3.0},
                            {"type": "length", "line": "l2", "value": 30.0}
                        ]
                    }
                }),
            )
            .unwrap();
        session
            .execute("add", &json!({"name": "flange1", "op": "flange", "path": true, "inputs": ["plate1", "group1", "sketch2"], "radius": 2.0}))
            .unwrap();
        add_flat_circle_cut(&mut session, "front", "cut_joggle", datum_math::Vec3::new(168.0, 80.0, 2.0), 8.0);
        let body = session.value("cut_joggle").unwrap().body().unwrap();
        assert_eq!(body.shape(), (1, 1));
        tessellate_ok(body);
        assert_eq!(session.flat_of("cut_joggle").unwrap().counts()[2], 1);

        // 5. Cut across the joggle corner / arc a2-a3 (test23.json-style).
        let (cx, cy, r_base) = (71.41011636407126_f64, 164.86084820556852_f64, 200.0 - 71.41011636407126_f64);
        let mid_r = r_base - 32.0;
        let inv_s2 = std::f64::consts::FRAC_1_SQRT_2;
        add_flat_circle_cut(&mut session, "front", "cut_joggle_arc", datum_math::Vec3::new(cx + mid_r * inv_s2, cy + mid_r * inv_s2, 2.0), 12.0);
        let arc_body = session.value("cut_joggle_arc").unwrap().body().unwrap();
        assert_eq!(arc_body.shape(), (1, 1));
        tessellate_ok(arc_body);
        assert_eq!(session.flat_of("cut_joggle_arc").unwrap().counts()[2], 1);
    }
}

#[test]
fn flange_on_rolled_cylinder_rim_builds_and_unfolds() {
    let mut session = Session::default();
    session
        .execute(
            "add",
            &json!({
                "name": "sketch1", "op": "sketch",
                "plane": {"origin": [0.0, 0.0, 0.0], "normal": [0.0, 0.0, 1.0], "x_axis": [1.0, 0.0, 0.0]},
                "sketch": {
                    "points": {
                        "a0": [0.0, -10.0], "a1": [0.0, 110.0],
                        "p0": [-60.0, 0.0], "p1": [-60.0, 100.0]
                    },
                    "lines": {
                        "l1": {"from": "a0", "to": "a1", "construction": true},
                        "l2": {"from": "p0", "to": "p1"}
                    }
                }
            }),
        )
        .unwrap();
    session
        .execute("add", &json!({"name": "rolled1", "op": "rolled", "inputs": ["sketch1"], "axis": "l1", "angle": 360.0, "gap": 2.0, "side": "left", "thickness": 2.0, "k_factor": 0.44}))
        .unwrap();

    let rolled = session.value("rolled1").unwrap().body().unwrap().clone();
    let half = |h: datum_brep::Ix| rolled.half_edges()[h as usize];
    let face_of = |h: datum_brep::Ix| rolled.loops()[half(h).loop_ix as usize].face;
    let rim_edge = rolled
        .edges()
        .iter()
        .find(|e| {
            let Some(datum_brep::Curve::Arc(_)) = rolled.edge_curve(e) else { return false };
            let [a, b] = [e.half, half(e.half).twin];
            let has_outer = [face_of(a), face_of(b)]
                .into_iter()
                .any(|f| matches!(rolled.faces()[f as usize].surface, datum_brep::Surface::Cylinder(c) if c.convex));
            let p = rolled.point(half(a).origin);
            has_outer && (p.y - 100.0).abs() < 1e-4
        })
        .unwrap();
    let rim_id = format!("{:?}", rim_edge.id);

    session.execute("add", &json!({"name": "group1", "op": "feature_group", "inputs": ["rolled1"], "edges": [rim_id]})).unwrap();

    // Place sketch2 on the plane at the rim start endpoint perpendicular to the rim tangent.
    let p_start = rolled.point(half(rim_edge.half).origin);
    let p_end = rolled.point(half(rolled.next(rim_edge.half)).origin);
    let curve = rolled.edge_curve(rim_edge).unwrap();
    let arc = curve.arc().unwrap();
    let r_vec = datum_math::Vec3::new(p_start.x - arc.center.x, 0.0, p_start.z - arc.center.z);
    let rad_len = r_vec.dot(r_vec).sqrt();
    let rad = r_vec * (1.0 / rad_len);
    let _ = p_end;
    let tang = arc.axis.cross(rad);
    let tang_len = tang.dot(tang).sqrt();
    let tang = tang * (1.0 / tang_len);
    // Sketch plane: origin at (0,0,0), x-axis = (0,1,0), y-axis = rad, normal = tang.
    let u0 = p_start.y;
    let v0 = rad_len;
    session
        .execute(
            "add",
            &json!({
                "name": "sketch2", "op": "sketch",
                "plane": {"origin": [0.0, 0.0, 0.0], "normal": [tang.x, tang.y, tang.z], "x_axis": [0.0, 1.0, 0.0]},
                "sketch": {
                    "points": {
                        "v1": [u0, v0],
                        "p1": [u0 + 14.357, v0 + 13.924],
                        "p2": [u0 + 14.357, v0 + 32.478]
                    },
                    "lines": {
                        "l1": {"from": "v1", "to": "p1"},
                        "l2": {"from": "p1", "to": "p2"}
                    }
                }
            }),
        )
        .unwrap();

    session
        .execute("add", &json!({"name": "flange1", "op": "flange", "path": true, "inputs": ["rolled1", "group1", "sketch2"], "radius": 2.0}))
        .unwrap();

    let body = session.value("flange1").unwrap().body().unwrap();
    assert_eq!(body.shape(), (1, 0));
    tessellate_ok(body);

    let flat = session.flat_of("flange1").unwrap();
    assert_eq!(flat.bend_curves.len(), 2);
    assert!(flat.size.x > 300.0 && flat.size.y > 120.0);

    // 1. Interior circular hole on the cylindrical body (y < 100).
    add_flat_circle_cut(&mut session, "front", "cut_cyl_body", datum_math::Vec3::new(120.0, 50.0, 0.0), 10.0);
    let b1 = session.value("cut_cyl_body").unwrap().body().unwrap();
    assert_eq!(b1.shape(), (1, 1));
    tessellate_ok(b1);
    assert_eq!(session.flat_of("cut_cyl_body").unwrap().counts()[2], 1);

    // 2. Interior circular hole crossing the torus bend + conical flange (y around 100..120).
    add_flat_circle_cut(&mut session, "front", "cut_cyl_bend", datum_math::Vec3::new(200.0, 108.0, 0.0), 10.0);
    let b2 = session.value("cut_cyl_bend").unwrap().body().unwrap();
    assert_eq!(b2.shape(), (1, 1));
    tessellate_ok(b2);
    assert_eq!(session.flat_of("cut_cyl_bend").unwrap().counts()[2], 1);

    // 3. Outer-edge notch crossing the free flange tip (y = total_h).
    let flat_h = session.flat_of("cut_cyl_bend").unwrap().size.y;
    session
        .execute(
            "add",
            &json!({
                "name": "sk_tip_notch", "op": "sketch", "inputs": ["cut_cyl_bend"], "flat": "front", "k_factor": 0.44,
                "sketch": {
                    "points": {
                        "p0": [260.0, flat_h - 8.0], "p1": [280.0, flat_h - 8.0],
                        "p2": [280.0, flat_h + 5.0], "p3": [260.0, flat_h + 5.0]
                    },
                    "lines": {
                        "l0": {"from": "p0", "to": "p1"}, "l1": {"from": "p1", "to": "p2"},
                        "l2": {"from": "p2", "to": "p3"}, "l3": {"from": "p3", "to": "p0"}
                    }
                }
            }),
        )
        .unwrap();
    session
        .execute("add", &json!({"name": "cut_tip_notch", "op": "extrude", "inputs": ["cut_cyl_bend", "sk_tip_notch"], "mode": "cut", "through": true, "wall": true}))
        .unwrap();
    let b3 = session.value("cut_tip_notch").unwrap().body().unwrap();
    assert_eq!(b3.shape(), (1, 1));
    tessellate_ok(b3);
    assert_eq!(session.flat_of("cut_tip_notch").unwrap().counts()[2], 1);

    // 4. Multi-seam circle cut (exact test24.json sketch4 geometry) crossing cylinder, bends, cone, lip, and tip rim.
    session
        .execute(
            "add",
            &json!({
                "name": "sk_multi_circle", "op": "sketch", "inputs": ["flange1"], "flat": "front", "k_factor": 0.44,
                "sketch": {
                    "points": {"p1": [90.64966204671805, 116.15741039687336]},
                    "circles": {"c1": {"center": "p1", "diameter": 63.316205}}
                }
            }),
        )
        .unwrap();
    session
        .execute("add", &json!({"name": "cut_multi_circle", "op": "extrude", "inputs": ["flange1", "sk_multi_circle"], "mode": "cut", "through": true, "wall": true}))
        .unwrap();
    let b4 = session.value("cut_multi_circle").unwrap().body().unwrap();
    assert_eq!(b4.shape(), (1, 0));
    tessellate_ok(b4);
    let lip_face = b4
        .faces()
        .iter()
        .find(|f| matches!(f.surface, datum_brep::Surface::Plane(p) if p.origin.y > 110.0 && (p.normal.y - 1.0).abs() < 1e-4))
        .unwrap();
    let lip_id = format!("{:?}", lip_face.id);
    assert!(session.flat_of("cut_multi_circle").is_ok());
    session
        .execute(
            "add",
            &json!({
                "name": "sk_3d_lip", "op": "sketch", "inputs": ["cut_multi_circle"], "face": lip_id,
                "sketch": {
                    "points": {"p1": [42.68, 75.15]},
                    "circles": {"c1": {"center": "p1", "diameter": 8.0}}
                }
            }),
        )
        .unwrap();
    session
        .execute(
            "add",
            &json!({"name": "cut_3d_lip", "op": "extrude", "inputs": ["cut_multi_circle", "sk_3d_lip"], "mode": "cut", "through": true, "wall": true}),
        )
        .unwrap();
    let b5 = session.value("cut_3d_lip").unwrap().body().unwrap();
    assert_eq!(b5.shape(), (1, 1));
    tessellate_ok(b5);
    // 6. Cut from a 3D cylindrical body face (`Surface::Cylinder` with `k_factor`).
    let cyl_body = session.value("flange1").unwrap().body().unwrap();
    let cyl_face = cyl_body.faces().iter().find(|f| matches!(f.surface, datum_brep::Surface::Cylinder(c) if c.convex && c.radius < 65.0)).unwrap();
    let cyl_id = format!("{:?}", cyl_face.id);
    session
        .execute(
            "add",
            &json!({
                "name": "sk_3d_cyl", "op": "sketch", "inputs": ["flange1"], "face": cyl_id, "k_factor": 0.44,
                "sketch": {
                    "points": {"p1": [150.0, 50.0]},
                    "circles": {"c1": {"center": "p1", "diameter": 12.0}}
                }
            }),
        )
        .unwrap();
    session
        .execute(
            "add",
            &json!({"name": "cut_3d_cyl", "op": "extrude", "inputs": ["flange1", "sk_3d_cyl"], "mode": "cut", "through": true, "wall": true}),
        )
        .unwrap();
    let b6 = session.value("cut_3d_cyl").unwrap().body().unwrap();
    assert_eq!(b6.shape(), (1, 1));
    tessellate_ok(b6);
    assert!(session.flat_of("cut_3d_cyl").is_ok());
}

#[test]
fn flange_on_bent_sheet_rim_builds_unfolds_and_cuts_both_ways() {
    // Exact geometry of `test26.json`: L-shaped bent sheet (`sheet1`) with a 3-edge rim group
    // (`Plane -> Cylinder bend -> Plane`) and an angled profile sketch (`sketch2`).
    let mut session = Session::default();
    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sketch1", "op": "sketch",
                "plane": {"origin": [0.0, 0.0, 0.0], "x_axis": [0.0, 1.0, 0.0], "normal": [1.0, 0.0, 0.0]},
                "sketch": {
                    "points": {"p1": [100.0, 0.0], "p2": [100.0, 100.0]},
                    "lines": {"l1": {"from": "origin", "to": "p1"}, "l2": {"from": "p1", "to": "p2"}},
                    "constraints": [
                        {"type": "length", "line": "l1", "value": 100.0},
                        {"type": "horizontal", "line": "l1"},
                        {"type": "length", "line": "l2", "value": 100.0},
                        {"type": "vertical", "line": "l2"}
                    ]
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sheet1", "op": "sheet", "inputs": ["sketch1"],
                "path": "l1", "side": "left", "start": "p2", "z0": 0.0, "z1": 30.0,
                "thickness": 2.0, "radius": 2.0
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    // Pick the 3 edges on the outer/lower side along the `x = 30` rim (wall 1 -> bend -> wall 2).
    let sheet = session.value("sheet1").unwrap().body().unwrap();
    let half = |h: datum_brep::Ix| sheet.half_edges()[h as usize];
    let face_of = |h: datum_brep::Ix| sheet.loops()[half(h).loop_ix as usize].face;
    let is_outer_side = |f: datum_brep::Ix| match sheet.faces()[f as usize].surface {
        Surface::Plane(p) => {
            let l = p.normal.dot(p.normal).sqrt();
            let n = p.normal * (1.0 / l);
            (n.z + 1.0).abs() < 1e-6 || (n.y - 1.0).abs() < 1e-6
        }
        Surface::Cylinder(c) => c.convex,
        _ => false,
    };
    let on_rim = |f: datum_brep::Ix| matches!(sheet.faces()[f as usize].surface, Surface::Plane(p) if p.normal.x > 0.0 && p.normal.y.abs() < 1e-6 && p.normal.z.abs() < 1e-6);
    let rim_edges: Vec<String> = sheet
        .edges()
        .iter()
        .filter(|e| {
            let [a, b] = [e.half, half(e.half).twin];
            let (fa, fb) = (face_of(a), face_of(b));
            (is_outer_side(fa) && on_rim(fb)) || (is_outer_side(fb) && on_rim(fa))
        })
        .map(|e| format!("{:?}", e.id))
        .collect();
    assert_eq!(rim_edges.len(), 3, "expected 3 rim edges (wall + bend + wall)");

    // Attach vertex at `(30, 0, -2)` for `sketch2`.
    let v1_id = sheet
        .vertices()
        .iter()
        .find(|v| (v.point.x - 30.0).abs() < 1e-5 && v.point.y.abs() < 1e-5 && (v.point.z + 2.0).abs() < 1e-5)
        .map(|v| format!("{:?}", v.id))
        .unwrap();

    let reply = session.execute("add", &json!({"name": "group1", "op": "feature_group", "inputs": ["sheet1"], "edges": rim_edges})).unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sketch2", "op": "sketch", "inputs": ["sheet1"],
                "plane": {"origin": [0.0, 0.0, 0.0], "x_axis": [1.0, 0.0, 0.0], "normal": [0.0, -1.0, 0.0]},
                "project": {"v1": {"from": "sheet1", "id": v1_id, "at": [[30.0, -2.0]]}},
                "sketch": {
                    "points": {"p1": [42.830638340331895, -17.34192686006569]},
                    "lines": {"l1": {"from": "v1", "to": "p1"}},
                    "constraints": [{"type": "length", "line": "l1", "value": 20.0}]
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let reply = session
        .execute("add", &json!({"name": "flange1", "op": "flange", "path": true, "inputs": ["sheet1", "group1", "sketch2"], "radius": 2.0}))
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    let b0 = session.value("flange1").unwrap().body().unwrap();
    assert_eq!(b0.shape(), (1, 0));
    assert!(b0.faces().iter().any(|f| matches!(f.surface, Surface::Torus(_))), "bend transition needs Torus faces");
    assert!(b0.faces().iter().any(|f| matches!(f.surface, Surface::Cone(_))), "angled flange over bend needs Cone faces");
    tessellate_ok(b0);

    // Unfold: check dimensions and bend lines (1 longitudinal flange bend + 1 transverse main bend).
    let flat0 = session.flat_of("flange1").unwrap();
    assert!(flat0.overlaps.is_empty());
    assert_eq!(flat0.bend_curves.len(), 2, "expected 1 flange bend + 1 main sheet bend");
    let flat0_back = session.value("flange1").unwrap().unfold_sheet(true, 0.5).unwrap();
    assert_eq!(flat0_back.bend_curves.len(), 2);

    // 1. Cut from flat blank crossing the main bend (`Station` seam) and the flange bend (`Horizontal` seam).
    let mid_x = flat0.size.x * 0.5;
    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sk_flat_cross", "op": "sketch", "inputs": ["flange1"], "flat": "front", "k_factor": 0.5,
                "sketch": {
                    "points": {
                        "a": [mid_x - 10.0, 22.0], "b": [mid_x + 10.0, 22.0],
                        "c": [mid_x + 10.0, 42.0], "d": [mid_x - 10.0, 42.0]
                    },
                    "lines": {
                        "l1": {"from": "a", "to": "b"}, "l2": {"from": "b", "to": "c"},
                        "l3": {"from": "c", "to": "d"}, "l4": {"from": "d", "to": "a"}
                    }
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let reply = session
        .execute(
            "add",
            &json!({"name": "cut_flat", "op": "extrude", "inputs": ["flange1", "sk_flat_cross"], "mode": "cut", "through": true, "wall": true}),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let b1 = session.value("cut_flat").unwrap().body().unwrap();
    assert_eq!(b1.shape(), (1, 1));
    tessellate_ok(b1);
    let wall1_id = b1
        .faces()
        .iter()
        .find(|f| {
            matches!(f.surface, Surface::Plane(p) if p.normal.z < 0.0 && p.normal.x.abs() < 1e-5 && p.normal.y.abs() < 1e-5 && (p.origin.z + 2.0).abs() < 1e-4)
        })
        .map(|f| format!("{:?}", f.id))
        .unwrap();
    let flat1 = session.flat_of("cut_flat").unwrap();
    assert!(flat1.pieces.len() > flat0.pieces.len());

    // 2. Cut from a 3D planar sheet wall face (exact circle -> exact Circle in unfold!).
    let pl_wall = datum_ops::face_plane(session.value("cut_flat").unwrap().body().unwrap(), &wall1_id).unwrap();
    let target_w = datum_math::Vec3::new(15.0, 30.0, -2.0) - pl_wall.origin;
    let y_wall = pl_wall.normal.cross(pl_wall.x_axis);
    let c_wall = [target_w.dot(pl_wall.x_axis), target_w.dot(y_wall)];
    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sk_3d_wall", "op": "sketch", "inputs": ["cut_flat"], "face": wall1_id,
                "sketch": {
                    "points": {"c": c_wall},
                    "circles": {"h1": {"center": "c", "diameter": 8.0}}
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let reply = session
        .execute(
            "add",
            &json!({"name": "cut_3d_wall", "op": "extrude", "inputs": ["cut_flat", "sk_3d_wall"], "mode": "cut", "through": true, "wall": true}),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let b2 = session.value("cut_3d_wall").unwrap().body().unwrap();
    assert_eq!(b2.shape(), (1, 2));
    tessellate_ok(b2);
    let fw_id = b2
        .faces()
        .iter()
        .find(|f| {
            matches!(f.surface, Surface::Plane(p) if p.normal.y.abs() < 1e-5 && p.normal.x.abs() > 0.2 && p.normal.z.abs() > 0.2 && p.normal.z < 0.0)
        })
        .map(|f| format!("{:?}", f.id))
        .unwrap();
    let flat2 = session.flat_of("cut_3d_wall").unwrap();
    assert!(
        flat2.pieces.iter().any(|p| matches!(p, datum_ops::FlatPiece::Circle { radius, .. } if (*radius - 4.0).abs() < 1e-4)),
        "3D circular hole on planar sheet wall must appear as an exact Circle in the blank"
    );

    // 3. Cut from a 3D planar flange face (`band = 2`, on the straight leg of the flange).
    let b2_ref = session.value("cut_3d_wall").unwrap().body().unwrap();
    let pl_fw = datum_ops::face_plane(b2_ref, &fw_id).unwrap();
    let fw_ix = b2_ref.faces().iter().position(|f| format!("{:?}", f.id) == fw_id).unwrap() as datum_brep::Ix;
    let fw_pts: Vec<datum_math::Vec3> =
        b2_ref.face_loops(fw_ix).flat_map(|l| b2_ref.loop_half_edges(l)).map(|h| b2_ref.point(b2_ref.half_edges()[h as usize].origin)).collect();
    let fw_center = fw_pts.iter().copied().fold(datum_math::Vec3::ZERO, |a, b| a + b) * (1.0 / fw_pts.len() as f64);
    let y_fw = pl_fw.normal.cross(pl_fw.x_axis);
    let c_fw = [(fw_center - pl_fw.origin).dot(pl_fw.x_axis), (fw_center - pl_fw.origin).dot(y_fw)];
    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sk_3d_flange", "op": "sketch", "inputs": ["cut_3d_wall"], "face": fw_id,
                "sketch": {
                    "points": {"c": c_fw},
                    "circles": {"h2": {"center": "c", "diameter": 6.0}}
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let reply = session
        .execute(
            "add",
            &json!({"name": "cut_3d_flange", "op": "extrude", "inputs": ["cut_3d_wall", "sk_3d_flange"], "mode": "cut", "through": true, "wall": true}),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let b3 = session.value("cut_3d_flange").unwrap().body().unwrap();
    assert_eq!(b3.shape(), (1, 3));
    tessellate_ok(b3);

    // 4. Open-line kerf cut from flat blank + K-factor change on blank.
    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sk_line", "op": "sketch", "inputs": ["cut_3d_flange"], "flat": "front", "k_factor": 0.5,
                "sketch": {
                    "points": {"p0": [20.0, 10.0], "p1": [40.0, 10.0]},
                    "lines": {"l1": {"from": "p0", "to": "p1"}}
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let reply = session
        .execute(
            "add",
            &json!({"name": "cut_line", "op": "extrude", "inputs": ["cut_3d_flange", "sk_line"], "mode": "cut", "through": true, "wall": true, "kerf": 2.0}),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let b4 = session.value("cut_line").unwrap().body().unwrap();
    assert_eq!(b4.shape(), (1, 4));
    tessellate_ok(b4);
    let flat4_k = session.value("cut_line").unwrap().unfold_sheet(false, 0.35).unwrap();
    assert!(flat4_k.overlaps.is_empty());
    let flat4_back = session.value("cut_line").unwrap().unfold_sheet(true, 0.35).unwrap();
    assert!(flat4_back.overlaps.is_empty());

    // 5. Multi-segment profile (flat + bend + flat) along the same 3-edge bent rim.
    for name in ["cut_line", "sk_line", "cut_3d_flange", "sk_3d_flange", "cut_3d_wall", "sk_3d_wall", "cut_flat", "sk_flat_cross"] {
        session.execute("remove", &json!({"name": name})).unwrap();
    }
    let reply = session
        .execute(
            "edit",
            &json!({
                "name": "sketch2",
                "sketch": {
                    "points": {"p1": [45.0, -2.0], "p2": [45.0, -18.0]},
                    "lines": {"l1": {"from": "v1", "to": "p1"}, "l2": {"from": "p1", "to": "p2"}},
                    "constraints": [{"type": "fix", "point": "p1"}, {"type": "fix", "point": "p2"}]
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let b_multi = session.value("flange1").unwrap().body().unwrap();
    assert_eq!(b_multi.shape(), (1, 0));
    tessellate_ok(b_multi);
    let flat_multi = session.flat_of("flange1").unwrap();
    assert!(flat_multi.overlaps.is_empty());
    assert_eq!(flat_multi.bend_curves.len(), 2);
}

#[test]
fn mirror_flange_on_bent_sheet_rim_auto_and_manual_with_unfold_and_cuts() {
    // Geometry of updated `test26.json`: mirror `flange1` onto the opposite rim (`x = 0`) using
    // both automatic midplane and explicit work plane, then verify unfold and bidirectional cuts.
    let mut session = Session::default();
    session
        .execute(
            "add",
            &json!({
                "name": "sketch1", "op": "sketch",
                "plane": {"origin": [0.0, 0.0, 0.0], "x_axis": [0.0, 1.0, 0.0], "normal": [1.0, 0.0, 0.0]},
                "sketch": {
                    "points": {"p1": [100.0, 0.0], "p2": [100.0, 100.0]},
                    "lines": {"l1": {"from": "origin", "to": "p1"}, "l2": {"from": "p1", "to": "p2"}},
                    "constraints": [
                        {"type": "length", "line": "l1", "value": 100.0},
                        {"type": "horizontal", "line": "l1"},
                        {"type": "length", "line": "l2", "value": 100.0},
                        {"type": "vertical", "line": "l2"}
                    ]
                }
            }),
        )
        .unwrap();
    session
        .execute(
            "add",
            &json!({
                "name": "sheet1", "op": "sheet", "inputs": ["sketch1"],
                "path": "l1", "side": "left", "start": "p2", "z0": 0.0, "z1": 30.0,
                "thickness": 2.0, "radius": 2.0
            }),
        )
        .unwrap();

    let sheet = session.value("sheet1").unwrap().body().unwrap();
    let half = |h: datum_brep::Ix| sheet.half_edges()[h as usize];
    let face_of = |h: datum_brep::Ix| sheet.loops()[half(h).loop_ix as usize].face;
    let is_outer_side = |f: datum_brep::Ix| match sheet.faces()[f as usize].surface {
        Surface::Plane(p) => {
            let l = p.normal.dot(p.normal).sqrt();
            let n = p.normal * (1.0 / l);
            (n.z + 1.0).abs() < 1e-6 || (n.y - 1.0).abs() < 1e-6
        }
        Surface::Cylinder(c) => c.convex,
        _ => false,
    };
    let on_rim = |f: datum_brep::Ix| matches!(sheet.faces()[f as usize].surface, Surface::Plane(p) if p.normal.x > 0.0 && p.normal.y.abs() < 1e-6 && p.normal.z.abs() < 1e-6);
    let rim_edges: Vec<String> = sheet
        .edges()
        .iter()
        .filter(|e| {
            let [a, b] = [e.half, half(e.half).twin];
            let (fa, fb) = (face_of(a), face_of(b));
            (is_outer_side(fa) && on_rim(fb)) || (is_outer_side(fb) && on_rim(fa))
        })
        .map(|e| format!("{:?}", e.id))
        .collect();
    let v1_id = sheet
        .vertices()
        .iter()
        .find(|v| (v.point.x - 30.0).abs() < 1e-5 && v.point.y.abs() < 1e-5 && (v.point.z + 2.0).abs() < 1e-5)
        .map(|v| format!("{:?}", v.id))
        .unwrap();

    session.execute("add", &json!({"name": "group1", "op": "feature_group", "inputs": ["sheet1"], "edges": rim_edges})).unwrap();
    session
        .execute(
            "add",
            &json!({
                "name": "sketch2", "op": "sketch", "inputs": ["sheet1"],
                "plane": {"origin": [0.0, 0.0, 0.0], "x_axis": [1.0, 0.0, 0.0], "normal": [0.0, -1.0, 0.0]},
                "project": {"v1": {"from": "sheet1", "id": v1_id, "at": [[30.0, -2.0]]}},
                "sketch": {
                    "points": {"p1": [42.830638340331895, -17.34192686006569]},
                    "lines": {"l1": {"from": "v1", "to": "p1"}},
                    "constraints": [{"type": "length", "line": "l1", "value": 20.0}]
                }
            }),
        )
        .unwrap();
    session
        .execute("add", &json!({"name": "flange1", "op": "flange", "path": true, "inputs": ["sheet1", "group1", "sketch2"], "radius": 2.0}))
        .unwrap();
    let vol_single = session.value("flange1").unwrap().body().unwrap().volume();
    let flat_single = session.flat_of("flange1").unwrap();

    // Work plane at midplane `x = 15` (before mirror1 so we can switch between auto and manual).
    let reply = session.execute("add", &json!({"name": "mid", "op": "plane", "base": "yz", "offset": 15.0})).unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");

    // 1. Automatic midplane mirror of `flange1`.
    let reply = session.execute("mirror_cuts", &json!({"name": "mirror1", "body": "flange1", "sources": ["flange1"], "auto": true})).unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let mirrored = session.value("mirror1").unwrap().body().unwrap();
    assert_eq!(mirrored.shape(), (1, 0));
    assert!(mirrored.volume() > vol_single);
    assert_eq!(mirrored.faces().iter().filter(|f| matches!(f.surface, Surface::Torus(_))).count(), 4);
    assert_eq!(mirrored.faces().iter().filter(|f| matches!(f.surface, Surface::Cone(_))).count(), 6);
    tessellate_ok(mirrored);
    let vol_auto = mirrored.volume();

    // 2. Unfold has both flanges symmetrically + 3 bend curves (top flange, bottom flange, main bend).
    let flat_dual = session.flat_of("mirror1").unwrap();
    assert!(flat_dual.overlaps.is_empty());
    assert_eq!(flat_dual.bend_curves.len(), 3, "expected top flange + bottom flange + main sheet bend");
    let flange_w = flat_single.size.y - 30.0;
    assert!((flat_dual.size.y - (30.0 + 2.0 * flange_w)).abs() < 1e-6);
    assert!((flat_dual.size.x - flat_single.size.x).abs() < 1e-6);

    // 3. Explicit midplane (`support: "mid"`) produces the same volume.
    session.execute("remove", &json!({"name": "mirror1"})).unwrap();
    let reply = session.execute("mirror_cuts", &json!({"name": "mirror1", "body": "flange1", "sources": ["flange1"], "support": "mid"})).unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let mirrored_manual = session.value("mirror1").unwrap().body().unwrap();
    assert!((mirrored_manual.volume() - vol_auto).abs() < 1e-6);
    tessellate_ok(mirrored_manual);

    // 4. Cut from flat blank crossing the mirrored (bottom) flange bend and the sheet wall.
    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sk_flat_bot", "op": "sketch", "inputs": ["mirror1"], "flat": "front", "k_factor": 0.5,
                "sketch": {
                    "points": {
                        "a": [30.0, flange_w - 8.0], "b": [50.0, flange_w - 8.0],
                        "c": [50.0, flange_w + 8.0], "d": [30.0, flange_w + 8.0]
                    },
                    "lines": {
                        "l1": {"from": "a", "to": "b"}, "l2": {"from": "b", "to": "c"},
                        "l3": {"from": "c", "to": "d"}, "l4": {"from": "d", "to": "a"}
                    }
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let reply = session
        .execute(
            "add",
            &json!({"name": "cut_bot", "op": "extrude", "inputs": ["mirror1", "sk_flat_bot"], "mode": "cut", "through": true, "wall": true}),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let b_cut = session.value("cut_bot").unwrap().body().unwrap();
    assert_eq!(b_cut.shape(), (1, 1));
    tessellate_ok(b_cut);

    // 5. Cut from a 3D planar face of the mirrored (bottom) flange (`x < 0`).
    let bot_flange_face_id = b_cut
        .faces()
        .iter()
        .find(|f| matches!(f.surface, Surface::Plane(p) if p.origin.x < -1.0 && p.normal.y.abs() < 1e-5 && p.normal.x > 0.2 && p.normal.z < -0.2))
        .map(|f| format!("{:?}", f.id))
        .unwrap();
    let pl_bf = datum_ops::face_plane(b_cut, &bot_flange_face_id).unwrap();
    let bf_ix = b_cut.faces().iter().position(|f| format!("{:?}", f.id) == bot_flange_face_id).unwrap() as datum_brep::Ix;
    let bf_pts: Vec<datum_math::Vec3> =
        b_cut.face_loops(bf_ix).flat_map(|l| b_cut.loop_half_edges(l)).map(|h| b_cut.point(b_cut.half_edges()[h as usize].origin)).collect();
    let bf_center = bf_pts.iter().copied().fold(datum_math::Vec3::ZERO, |a, b| a + b) * (1.0 / bf_pts.len() as f64);
    let y_bf = pl_bf.normal.cross(pl_bf.x_axis);
    let c_bf = [(bf_center - pl_bf.origin).dot(pl_bf.x_axis), (bf_center - pl_bf.origin).dot(y_bf)];
    let reply = session
        .execute(
            "add",
            &json!({
                "name": "sk_3d_bot", "op": "sketch", "inputs": ["cut_bot"], "face": bot_flange_face_id,
                "sketch": {
                    "points": {"c": c_bf},
                    "circles": {"h1": {"center": "c", "diameter": 6.0}}
                }
            }),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let reply = session
        .execute(
            "add",
            &json!({"name": "cut_3d_bot", "op": "extrude", "inputs": ["cut_bot", "sk_3d_bot"], "mode": "cut", "through": true, "wall": true}),
        )
        .unwrap();
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let b_cut2 = session.value("cut_3d_bot").unwrap().body().unwrap();
    assert_eq!(b_cut2.shape(), (1, 2));
    tessellate_ok(b_cut2);
    let flat_cut2 = session.flat_of("cut_3d_bot").unwrap();
    assert!(flat_cut2.pieces.iter().any(|p| matches!(p, datum_ops::FlatPiece::Circle { radius, .. } if (*radius - 3.0).abs() < 1e-4)));
}
