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
