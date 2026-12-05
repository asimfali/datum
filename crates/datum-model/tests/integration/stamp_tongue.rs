//! The sharp and rounded two-sketch tongues placed on a flat wall.
#![allow(clippy::unwrap_used, clippy::panic)]

use datum_brep::{Curve, Surface};
use datum_graph::Evaluator;
use datum_math::{Vec2, Vec3};
use datum_model::Session;
use datum_ops::FlatPiece;
use serde_json::{Value, json};
use std::path::Path;

const MODEL: &str = include_str!("../../../../tests/models/stamp-tongue-straight.json");
const ROUNDED: &str = include_str!("../../../../tests/models/stamp-tongue-rounded.json");
const NOSE: &str = include_str!("../../../../tests/models/stamp-tongue-nose.json");
const FLANGE: &str = include_str!("../../../../tests/models/stamp-tongue-flange.json");

fn run(session: &mut Session, command: &str, params: Value) -> Value {
    session.execute(command, &params).unwrap_or_else(|error| panic!("{command}: {error}"))
}

fn model() -> Value {
    serde_json::from_str(MODEL).unwrap()
}

fn add_base(session: &mut Session, model: &Value) -> f64 {
    let features = model["features"].as_array().unwrap();
    for feature in &features[..3] {
        run(session, "add", feature.clone());
    }
    run(session, "mass_properties", json!({"name": "plate"}))["volume"].as_f64().unwrap()
}

fn add_stamp(session: &mut Session, model: &Value) -> Value {
    let stamp = model["features"].as_array().unwrap().iter().find(|f| f["name"] == "stamp").unwrap();
    run(session, "add", stamp.clone())
}

#[test]
fn a_sketch_on_either_side_of_a_stamped_blank_can_be_edited() {
    let model = model();
    let mut session = Session::default();
    add_base(&mut session, &model);
    add_stamp(&mut session, &model);
    let stamp = session.value("stamp").unwrap().hash();
    let flat = session.flat_of("stamp").unwrap();
    assert!(flat.pieces.len() > flat.outer.len(), "the stamp must have a cut on its blank");

    for side in ["front", "back"] {
        let reply = run(
            &mut session,
            "add",
            json!({"name": side, "op": "sketch", "inputs": ["stamp"], "flat": side, "k_factor": flat.k_factor,
                "project": {"blank": {"blank": "outline"}, "bends": {"blank": "bends"}}, "sketch": {}}),
        );
        assert_eq!(reply["failed"], json!([]), "{reply}");
        let before = session.value(side).unwrap().sketch().unwrap();
        assert_eq!(before.lines.len(), flat.outer.len());
        let before = before.hash;
        let edited = run(&mut session, "edit_sketch", json!({"name": side, "points": {"mark": [5, 5]}}));
        assert_eq!(edited["failed"], json!([]), "{edited}");
        let sketch = session.value(side).unwrap().sketch().unwrap();
        assert_eq!(sketch.solved.points["mark"], Vec2::new(5.0, 5.0));
        assert_ne!(sketch.hash, before);
    }
    assert_eq!(session.value("stamp").unwrap().hash(), stamp);
    assert_eq!(session.flat_of("stamp").unwrap().as_ref(), flat.as_ref());
}

#[test]
fn a_closed_cut_outside_a_stamp_reaches_both_the_body_and_blank() {
    let model = model();
    let mut session = Session::default();
    add_base(&mut session, &model);
    add_stamp(&mut session, &model);
    let stamped = session.value("stamp").unwrap().clone();
    let flat = session.flat_of("stamp").unwrap();
    let slit = flat_line_ends(&mut session, "stamp");
    assert!(!slit.is_empty());
    let add_circle = |session: &mut Session, center: Vec2| {
        run(session, "edit_sketch", json!({"name": "layout", "points": {"center": center}, "circles": {"hole": {"center": "center", "diameter": 4}}}))
    };
    run(
        &mut session,
        "add",
        json!({"name": "layout", "op": "sketch", "flat": "front", "k_factor": flat.k_factor, "inputs": ["stamp"], "sketch": {}}),
    );
    add_circle(&mut session, Vec2::new(20.0, 20.0));
    let reply = run(
        &mut session,
        "add",
        json!({"name": "cut", "op": "extrude", "mode": "cut", "through": true, "wall": true, "inputs": ["stamp", "layout"]}),
    );
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let value = session.value("cut").unwrap();
    assert!(value.has_stamp());
    let (body, blank) = (value.body().unwrap(), value.blank().unwrap());
    body.validate().unwrap();
    blank.validate().unwrap();
    let volume = 8.0 * std::f64::consts::PI;
    close(stamped.body().unwrap().volume() - body.volume(), volume);
    close(stamped.blank().unwrap().volume() - blank.volume(), volume);
    let cut_flat = session.flat_of("cut").unwrap();
    assert_eq!(cut_flat.pieces.len(), flat.pieces.len() + 1);
    let (center, radius) = cut_flat
        .pieces
        .iter()
        .find_map(|p| match p {
            FlatPiece::Circle { center, radius } => Some((*center, *radius)),
            _ => None,
        })
        .expect("one circle in the cut blank");
    close(center.x, 20.0);
    close(center.y, 20.0);
    close(radius, 2.0);
    assert!(cut_flat.dxf().contains("\nCIRCLE\n"));
    for id in &flat.ids {
        assert!(cut_flat.ids.contains(id), "lost blank piece {id:?}");
    }

    let [a, b] = slit[0];
    let reply = add_circle(&mut session, Vec2::new(0.5 * (a.x + b.x), 0.5 * (a.y + b.y)));
    assert!(reply.to_string().contains("must be clear of the formed stamp"), "{reply}");
    assert_eq!(session.value("stamp").unwrap().hash(), stamped.hash());
}

#[test]
fn an_open_cut_outside_a_stamp_is_one_pass_on_the_blank() {
    let model = model();
    let mut session = Session::default();
    add_base(&mut session, &model);
    add_stamp(&mut session, &model);
    let base = session.flat_of("stamp").unwrap();
    let ends = [Vec2::new(20.0, 20.0), Vec2::new(30.0, 20.0)];
    run(
        &mut session,
        "add",
        json!({"name": "layout", "op": "sketch", "flat": "front", "k_factor": base.k_factor, "inputs": ["stamp"],
        "sketch": {"points": {"a": ends[0], "b": ends[1]}, "lines": {"slit": {"from": "a", "to": "b"}}}}),
    );
    let reply = run(
        &mut session,
        "add",
        json!({"name": "cut", "op": "extrude", "mode": "cut", "through": true, "wall": true,
        "kerf": 0.2, "inputs": ["stamp", "layout"]}),
    );
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let stamped = session.value("stamp").unwrap().body().unwrap();
    let cut = session.value("cut").unwrap();
    let body = cut.body().unwrap();
    body.validate().unwrap();
    close(stamped.volume() - body.volume(), 10.0 * 0.2 * 2.0);
    let edge = datum_ops::flange_edges(cut.blank().unwrap())
        .into_iter()
        .find(|(_, ends)| ends.iter().all(|p| p.y == 100.0))
        .expect("an outside edge away from the stamp")
        .0;
    let flat = session.flat_of("cut").unwrap();
    assert_eq!(flat.pieces.len(), base.pieces.len() + 1);
    assert!(flat.pieces.iter().any(|p| matches!(p, FlatPiece::Line(a, b) if [*a, *b] == ends)));
    for id in &base.ids {
        assert!(flat.ids.contains(id), "lost blank piece {id:?}");
    }
    assert_eq!(flat.dxf().lines().filter(|s| *s == "LINE").count(), base.dxf().lines().filter(|s| *s == "LINE").count() + 1);

    let reply = run(
        &mut session,
        "add",
        json!({"name": "flanged", "op": "flange", "height": 20, "radius": 2, "edges": [format!("{edge:?}")], "inputs": ["cut"]}),
    );
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let flanged = session.value("flanged").unwrap();
    assert!(flanged.has_stamp());
    let body = flanged.body().unwrap();
    body.validate().unwrap();
    flanged.blank().unwrap().validate().unwrap();
    close(body.volume(), flanged.blank().unwrap().volume());
    let flange_flat = session.flat_of("flanged").unwrap();
    assert_eq!(flange_flat.bends.len(), 2);
    let [o, x, y, _] = flat.frame.unwrap();
    let [fo, fx, fy, _] = flange_flat.frame.unwrap();
    let mapped = |p: Vec2| {
        let offset = o + x * p.x + y * p.y - fo;
        Vec2::new(offset.dot(fx), offset.dot(fy))
    };
    let same_line = |a: Vec2, b: Vec2, piece: &FlatPiece| match piece {
        FlatPiece::Line(c, d) => (near(mapped(a), *c) && near(mapped(b), *d)) || (near(mapped(a), *d) && near(mapped(b), *c)),
        _ => false,
    };
    assert!(flange_flat.pieces.iter().any(|p| same_line(ends[0], ends[1], p)), "{:?}", flange_flat.pieces);
    for (id, piece) in base.ids[base.outer.end..].iter().zip(&base.pieces[base.outer.end..]) {
        let FlatPiece::Line(a, b) = piece else { panic!("expected a straight stamp cut") };
        assert!(flange_flat.ids.iter().zip(&flange_flat.pieces).any(|(new_id, p)| new_id == id && same_line(*a, *b, p)));
    }
}

fn feature(session: &mut Session, name: &str) -> Value {
    run(session, "inspect", json!({}))["features"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == name)
        .unwrap_or_else(|| panic!("no feature {name}"))
        .clone()
}

fn close(a: f64, b: f64) {
    assert!((a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0), "{a} vs {b}");
}

fn flat_line_ends(session: &mut Session, name: &str) -> Vec<[Vec2; 2]> {
    let flat = session.flat_of(name).unwrap_or_else(|error| panic!("flat {name}: {error}"));
    flat.pieces
        .iter()
        .enumerate()
        .filter(|(i, _)| !flat.outer.contains(i))
        .filter_map(|(_, piece)| match piece {
            FlatPiece::Line(a, b) => Some([*a, *b]),
            _ => None,
        })
        .collect()
}

fn near(a: Vec2, b: Vec2) -> bool {
    (a.x - b.x).abs() <= 1e-9 && (a.y - b.y).abs() <= 1e-9
}

fn cut_x_bounds(session: &mut Session, body: &str) -> (f64, f64) {
    flat_line_ends(session, body)
        .iter()
        .flat_map(|line| line.iter().map(|p| p.x))
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), x| (lo.min(x), hi.max(x)))
}

#[test]
fn a_tongue_on_a_perforated_flange_preserves_the_fold_and_develops_its_cut() {
    let model: Value = serde_json::from_str(FLANGE).unwrap();
    let features = model["features"].as_array().unwrap();
    let mut session = Session::default();
    for input in features {
        let reply = run(&mut session, "add", input.clone());
        assert_eq!(reply["failed"], json!([]), "{input}: {reply}");
    }
    let original = session.value("perforated").unwrap().body().unwrap();
    let formed = session.value("stamp").unwrap().body().unwrap();
    formed.validate().unwrap();
    close(formed.volume(), original.volume());
    for old in original.faces() {
        let changed = formed.faces().iter().find(|f| f.id == old.id).expect("the original face ID must survive");
        assert_eq!(changed.surface, old.surface);
    }

    let mut unfold = features.last().unwrap().clone();
    for (side, home) in [("front", unfold["face"].clone()), ("back", json!("959b4b5608be700285cbdc117b2d2ad2"))] {
        let original_blank = format!("original_{side}");
        unfold["name"] = json!(original_blank);
        unfold["inputs"] = json!(["perforated"]);
        unfold["face"] = home;
        run(&mut session, "add", unfold.clone());
        let stamped_blank = format!("stamped_{side}");
        unfold["name"] = json!(stamped_blank);
        unfold["inputs"] = json!(["stamp"]);
        run(&mut session, "add", unfold.clone());
        let base = session.flat_of(&original_blank).unwrap();
        let flat = session.flat_of(&stamped_blank).unwrap();
        assert_eq!(flat.size, base.size);
        assert_eq!(flat.bends, base.bends);
        assert_eq!(flat.bend_ids, base.bend_ids);
        assert_eq!(base.bends.len(), 2, "the original bend has two tangent lines");
        assert_eq!(flat.outer, base.outer);
        assert_eq!(&flat.pieces[..base.pieces.len()], base.pieces);
        assert_eq!(&flat.ids[..base.ids.len()], base.ids);
        let center = base
            .pieces
            .iter()
            .find_map(|piece| match piece {
                FlatPiece::Circle { center, radius } | FlatPiece::Arc { center, radius, .. } if (*radius - 3.0).abs() < 1e-9 => Some(*center),
                _ => None,
            })
            .expect("the flange hole stays in the developed blank");
        let [FlatPiece::Line(left, a), FlatPiece::Line(b, c), FlatPiece::Line(d, right)] = &flat.pieces[base.pieces.len()..] else {
            panic!("expected the stamp's three open cut segments");
        };
        assert!(near(*a, *b) && near(*c, *d));
        close((left.x + right.x) / 2.0, center.x);
        close((left.x - right.x).abs(), 10.0);
        close(left.y, right.y);
        assert!(left.y > a.y && a.y > center.y);
    }
}

#[test]
fn an_existing_flange_hole_in_the_stamp_window_is_refused() {
    for at in [[47, 20], [47, 25]] {
        let mut model: Value = serde_json::from_str(FLANGE).unwrap();
        model["features"][3]["sketch"]["points"]["center"] = json!(at);
        model["features"][3]["sketch"]["circles"]["hole"]["diameter"] = json!(2);
        stamp_window_is_refused(&model, &format!("hole at {at:?}"));
    }
}

#[test]
fn a_stamp_window_crossing_the_flange_bend_is_refused() {
    let mut model: Value = serde_json::from_str(FLANGE).unwrap();
    // The 10 mm wide cut spans z = 3..13. The flat flange starts at z = 4.
    model["features"][5]["sketch"]["points"]["p1"] = json!([40, 8]);
    stamp_window_is_refused(&model, "cut across the bend seam");
}

fn stamp_window_is_refused(model: &Value, placement: &str) {
    let mut session = Session::default();
    let features = model["features"].as_array().unwrap();
    let (last, inputs) = features.split_last().unwrap();
    for input in inputs {
        run(&mut session, "add", input.clone());
    }
    assert!(session.value("perforated").unwrap().body().unwrap().validate().is_ok());
    let error = session.value("stamp").unwrap_err();
    assert!(error.contains("window"), "unexpected error for {placement}: {error}");
    run(&mut session, "add", last.clone());
    assert!(session.value("blank").is_err(), "a failed stamp must not export a blank");
}

#[test]
fn independent_edits_to_embedded_sketches_rebuild_the_stamp_and_blank() {
    let mut session = Session::default();
    let mut model = model();
    add_base(&mut session, &model);
    run(&mut session, "set_parameter", json!({"name": "nose", "value": 5}));
    model["features"][3]["part"]["parameters"][0]["value"] = json!(4);
    model["features"][3]["params"] = json!({"nose_length": "nose"});
    add_stamp(&mut session, &model);
    run(&mut session, "add", model["features"][4].clone());
    let section = session.forming_sketch("stamp", "section").unwrap();
    let boundary = session.forming_sketch("stamp", "boundary").unwrap();
    assert_eq!(section.params["nose_length"], 5.0);
    assert_eq!(boundary.sources[0].0, "section");
    assert_eq!(boundary.feature["sketch"]["metadata"]["root"]["stamp.role"], "transition");
    assert!(session.forming_sketch("plate", "section").is_none());
    assert!(session.forming_sketch("stamp", "places").is_none());

    let hashes = |s: &Session| ["stamp", "blank"].map(|n| s.evaluation().results[s.graph().find(n).unwrap() as usize].as_ref().unwrap().hash());
    let baseline = hashes(&session);
    let raised = json!({"component": "stamp", "name": "section",
        "points": {"root_top": [0, 3.5], "shoulder": [5, 3.5], "nose_tip": [9.82962913144534, 4.794095225512604]}});
    run(&mut session, "edit_sketch", raised);
    let higher = hashes(&session);
    assert!(higher.into_iter().zip(baseline).all(|(a, b)| a != b));
    assert_eq!(session.forming_sketch("stamp", "section").unwrap().id, section.id);
    assert_eq!(session.forming_sketch("stamp", "boundary").unwrap().feature, boundary.feature);

    let widened = json!({"component": "stamp", "name": "boundary",
        "points": {"root_left": [0, -6], "root_right": [0, 6], "tip_left": [9.82962913144534, -6], "tip_right": [9.82962913144534, 6]}});
    run(&mut session, "edit_sketch", widened);
    let wider = hashes(&session);
    assert!(wider.into_iter().zip(higher).all(|(a, b)| a != b));
    assert_eq!(session.forming_sketch("stamp", "boundary").unwrap().id, boundary.id);
    for expected in [higher, baseline] {
        run(&mut session, "undo", json!({}));
        assert_eq!(hashes(&session), expected);
    }
    run(&mut session, "redo", json!({}));
    assert_eq!(hashes(&session), higher);
    run(&mut session, "redo", json!({}));
    assert_eq!(hashes(&session), wider);

    let no_role = json!({"component": "stamp", "name": "boundary", "elements": ["tip"], "remove": ["stamp.role"]});
    run(&mut session, "edit_metadata", no_role);
    assert!(session.evaluation().results[3].is_err());
    assert!(session.forming_sketch("stamp", "boundary").is_some());
    let restore_role = json!({"component": "stamp", "name": "boundary", "elements": ["tip"], "set": {"stamp.role": "cut"}});
    run(&mut session, "edit_metadata", restore_role);
    assert_eq!(hashes(&session), wider);

    for (kind, key, value) in [("angle", "degrees", 25), ("length", "value", 6)] {
        let profile = session.forming_sketch("stamp", "section").unwrap();
        let constraints = profile.feature["sketch"]["constraints"].as_array().unwrap();
        let old = constraints.iter().find(|c| c["type"] == kind).unwrap();
        let mut new = old.clone();
        new[key] = json!(value);
        let before = hashes(&session);
        run(
            &mut session,
            "edit_sketch",
            json!({"component": "stamp", "name": "section",
            "remove_constraints": [old], "add_constraints": [new]}),
        );
        assert!(hashes(&session).into_iter().zip(before).all(|(a, b)| a != b));
    }
}

fn top_height(session: &mut Session, body: &str) -> f64 {
    let faces = run(session, "query_faces", json!({"name": body, "normal": [0, 0, 1]}));
    faces["faces"].as_array().unwrap().iter().filter_map(|face| face["offset"].as_f64()).max_by(f64::total_cmp).unwrap()
}

fn put_sheet_rule(session: &mut Session, name: &str, thickness: f64) {
    run(
        session,
        "put_library",
        json!({"level": "rule", "element": {"name": name, "kind": "sheet", "material": "Steel", "thickness": thickness, "radius": "t"}}),
    );
}

/// The model entry forms one body without changing the nominal amount of sheet material; the
/// blank exposes the three open cut edges, ending at the free end of the window in the wall.
#[test]
fn straight_tongue_forms_one_volume_preserving_body_and_unfolds_its_cut() {
    let model = model();
    let mut session = Session::default();
    let original = add_base(&mut session, &model);
    add_stamp(&mut session, &model);
    let stamp = feature(&mut session, "stamp");
    assert!(stamp.get("error").is_none(), "{stamp}");

    let body = run(&mut session, "mass_properties", json!({"name": "stamp"}));
    assert!(body.get("error").is_none(), "{body}");
    close(original, body["volume"].as_f64().unwrap());

    // A regular unfold feature runs the same flat preview path used by manufacturing exports.
    let blank = model["features"].as_array().unwrap().iter().find(|f| f["name"] == "blank").unwrap();
    run(&mut session, "add", blank.clone());
    let lines = flat_line_ends(&mut session, "blank");
    assert_eq!(lines.len(), 3, "cut should contain the two sides and free end");
    let body_flat = session.flat_of("stamp").unwrap();
    assert_eq!(flat_line_ends(&mut session, "stamp").len(), 3);
    close(body_flat.size.x, session.flat_of("blank").unwrap().size.x);
    close(body_flat.size.y, session.flat_of("blank").unwrap().size.y);

    // Three connected cut segments have two free ends at the root; the cut stays open.
    let mut endpoints: Vec<Vec2> = lines.iter().flat_map(|line| line.iter().copied()).collect();
    endpoints.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    let mut odd = 0;
    let mut i = 0;
    while i < endpoints.len() {
        let mut j = i + 1;
        while j < endpoints.len() && near(endpoints[j], endpoints[i]) {
            j += 1;
        }
        if (j - i) % 2 == 1 {
            odd += 1;
        }
        i = j;
    }
    assert_eq!(odd, 2, "cut must remain an open chain");

    let xs = lines.iter().flat_map(|line| line.iter().map(|p| p.x));
    let (xmin, xmax) = xs.fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), x| (lo.min(x), hi.max(x)));
    let root_ends = lines.iter().flat_map(|line| line.iter()).filter(|p| (p.x - 42.0).abs() <= 1e-9).count();
    assert_eq!(root_ends, 2, "the two cut sides start at the root station (x={xmin}..{xmax})");
    let free_walls = run(&mut session, "query_faces", json!({"name": "stamp", "normal": [-1, 0, 0]}));
    let far_wall = free_walls["faces"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|face| face["offset"].as_f64().map(|x| -x))
        .filter(|x| (42.0..60.0).contains(x))
        .max_by(f64::total_cmp)
        .expect("formed free-end wall");
    close(xmax, far_wall);
}

/// The transition must land on a supported interior wall, not run off the plate edge.
#[test]
fn straight_tongue_rejects_a_transition_on_the_plate_edge() {
    let mut model = model();
    model["features"][2]["sketch"]["points"]["p1"] = json!([0, 30]);
    let mut session = Session::default();
    add_base(&mut session, &model);
    add_stamp(&mut session, &model);
    let stamp = feature(&mut session, "stamp");
    assert!(stamp.get("error").is_some(), "placement on the edge unexpectedly built: {stamp}");
}

/// A tongue that runs across an existing opening is refused instead of bridging unsupported
/// empty space in the sheet.
#[test]
fn straight_tongue_rejects_crossing_a_window() {
    let mut model = model();
    model["features"][0]["sketch"]["points"]["window_center"] = json!([45, 30]);
    model["features"][0]["sketch"]["circles"]["window"] = json!({"center": "window_center", "diameter": 4});
    let mut session = Session::default();
    add_base(&mut session, &model);
    add_stamp(&mut session, &model);
    let stamp = feature(&mut session, "stamp");
    assert!(stamp.get("error").is_some(), "tongue crossing the window unexpectedly built: {stamp}");
}

/// The section length parameter also drives the plan boundary, so changing it keeps both sketches
/// joined at the free end and preserves the amount of sheet material.
#[test]
fn straight_tongue_parameter_updates_both_profiles() {
    let mut model = model();
    model["features"][3]["params"] = json!({"nose_length": 5.25});
    let mut session = Session::default();
    let original = add_base(&mut session, &model);
    add_stamp(&mut session, &model);
    let stamp = feature(&mut session, "stamp");
    assert!(stamp.get("error").is_none(), "{stamp}");
    let formed = run(&mut session, "mass_properties", json!({"name": "stamp"}));
    close(original, formed["volume"].as_f64().unwrap());
}

/// An assigned sheet rule rebuilds both the plate and its tongue. The 1 mm rule reduces both
/// volumes, lengthens the developed window by D291, and leaves the outer section three mm above
/// the wall surface.
#[test]
fn straight_tongue_tracks_a_sheet_rule_thickness_change() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("stamp_tongue_rule_{}", std::process::id()));
    std::fs::create_dir_all(root.join("part")).unwrap();
    std::fs::write(root.join("datum-project.json"), "{}").unwrap();

    let mut session = Session::default();
    run(&mut session, "save", json!({"path": root.join("part/model.json")}));
    run(&mut session, "put_library", json!({"level": "material", "element": {"name": "Steel", "density": 7850}}));
    put_sheet_rule(&mut session, "Sheet", 2.0);

    let model = model();
    for item in &model["features"].as_array().unwrap()[..3] {
        run(&mut session, "add", item.clone());
    }
    run(&mut session, "set_part", json!({"body": "plate", "rule": "Sheet"}));
    add_stamp(&mut session, &model);

    let plate_2 = run(&mut session, "mass_properties", json!({"name": "plate"}))["volume"].as_f64().unwrap();
    let stamp_2 = run(&mut session, "mass_properties", json!({"name": "stamp"}))["volume"].as_f64().unwrap();
    close(plate_2, stamp_2);
    close(plate_2, 40_000.0);
    let (root_2, far_2) = cut_x_bounds(&mut session, "stamp");
    let window_2 = far_2 - root_2;
    let outside_2 = top_height(&mut session, "stamp") - 2.0;

    put_sheet_rule(&mut session, "Sheet", 1.0);
    let plate_1 = run(&mut session, "mass_properties", json!({"name": "plate"}))["volume"].as_f64().unwrap();
    let stamp_1 = run(&mut session, "mass_properties", json!({"name": "stamp"}))["volume"].as_f64().unwrap();
    close(plate_1, stamp_1);
    close(plate_1, 20_000.0);
    assert!(plate_1 < plate_2, "plate volume did not follow rule: {plate_2} -> {plate_1}");
    assert!(stamp_1 < stamp_2, "formed body volume did not follow rule: {stamp_2} -> {stamp_1}");
    let (root_1, far_1) = cut_x_bounds(&mut session, "stamp");
    let window_1 = far_1 - root_1;
    assert!(window_1 > window_2, "1 mm sheet should have a longer developed window: {window_2} -> {window_1}");
    assert!((root_1 - root_2).abs() > 1e-9 || (far_1 - far_2).abs() > 1e-9, "the developed cut did not move");
    let outside_1 = top_height(&mut session, "stamp") - 1.0;
    close(outside_2, 3.0);
    close(outside_1, outside_2);

    put_sheet_rule(&mut session, "Sheet 0.5", 0.5);
    run(&mut session, "set_part", json!({"body": "plate", "rule": "Sheet 0.5"}));
    let plate_half = run(&mut session, "mass_properties", json!({"name": "plate"}))["volume"].as_f64().unwrap();
    let stamp_half = run(&mut session, "mass_properties", json!({"name": "stamp"}))["volume"].as_f64().unwrap();
    close(plate_half, 10_000.0);
    close(stamp_half, plate_half);
    let (root_half, far_half) = cut_x_bounds(&mut session, "stamp");
    assert!(far_half - root_half > window_1, "the 0.5 mm reference should further lengthen the blank: {window_1} -> {}", far_half - root_half);
    close(top_height(&mut session, "stamp") - 0.5, 3.0);
}

#[test]
fn rounded_tongue_develops_at_the_current_sheet_rule() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("rounded_tongue_rule_{}", std::process::id()));
    std::fs::create_dir_all(root.join("part")).unwrap();
    std::fs::write(root.join("datum-project.json"), "{}").unwrap();
    let mut session = Session::default();
    run(&mut session, "save", json!({"path": root.join("part/model.json")}));
    run(&mut session, "put_library", json!({"level": "material", "element": {"name": "Steel", "density": 7850}}));

    let model: Value = serde_json::from_str(ROUNDED).unwrap();
    add_base(&mut session, &model);
    add_stamp(&mut session, &model);
    run(&mut session, "add", model["features"][4].clone());
    let baseline = cut_x_bounds(&mut session, "stamp");

    let put = |session: &mut Session, name, t, radius: Value, k| {
        run(
            session,
            "put_library",
            json!({"level": "rule", "element": {
                "name": name, "kind": "sheet", "material": "Steel", "thickness": t, "radius": radius, "k_factor": k
            }}),
        );
    };
    put(&mut session, "Sheet", 1.0, json!("0.4 * t"), 0.5);
    run(&mut session, "set_part", json!({"body": "plate", "rule": "Sheet"}));
    assert_eq!(cut_x_bounds(&mut session, "stamp"), baseline);

    let check_length = |session: &mut Session, t, r, k| {
        let cut = flat_line_ends(session, "stamp");
        assert_eq!(cut.len(), 3);
        assert_eq!(cut, flat_line_ends(session, "blank"));
        let (root, far) = cut_x_bounds(session, "stamp");
        let straight = 13.0 - r - 2.0 * (r + t) - 2.0 * r * libm::tan(7.5_f64.to_radians());
        let arcs = (r + k * t) * 195_f64.to_radians();
        close(far - root, straight + arcs);
        (root, far)
    };
    check_length(&mut session, 1.0, 0.4, 0.5);
    put(&mut session, "Sheet", 1.0, json!(0.6), 0.5);
    let (root_r, far_r) = check_length(&mut session, 1.0, 0.6, 0.5);
    close((baseline.0 - root_r).abs(), 0.2);

    put(&mut session, "Sheet", 1.0, json!(0.6), 0.25);
    let (root_k, far_k) = check_length(&mut session, 1.0, 0.6, 0.25);
    close(root_k, root_r);
    close(far_r - far_k, 0.25 * 195_f64.to_radians());

    put(&mut session, "Thin sheet", 0.5, json!("0.4 * t"), 0.35);
    run(&mut session, "set_part", json!({"body": "plate", "rule": "Thin sheet"}));
    check_length(&mut session, 0.5, 0.2, 0.35);
    close(run(&mut session, "mass_properties", json!({"name": "plate"}))["volume"].as_f64().unwrap(), 10_000.0);
}

#[test]
fn nose_fillet_keeps_its_radius_in_the_tilted_face_and_in_the_blank() {
    let doc = datum_model::parse_doc(NOSE).unwrap();
    let (_, graph) = doc.graphs().into_iter().next().unwrap();
    let graph = graph.unwrap();
    let evaluation = Evaluator::default().evaluate(&graph);
    let stamp = evaluation.results[graph.find("stamp").unwrap() as usize].as_ref().unwrap();
    let body = stamp.body().unwrap();
    let axis = Vec3::new(-libm::sin(15_f64.to_radians()), 0.0, libm::cos(15_f64.to_radians()));
    let tip_radius = |r: f64| (r - 2.0).abs() < 1e-12;
    let nose: Vec<_> = body
        .faces()
        .iter()
        .filter_map(|face| match face.surface {
            Surface::Cylinder(c) if c.convex && tip_radius(c.radius) => Some(c),
            _ => None,
        })
        .collect();
    assert_eq!(nose.len(), 2);
    for cylinder in nose {
        close(cylinder.axis.dot(axis).abs(), 1.0);
    }
    let tip_arcs: Vec<_> = body
        .edges()
        .iter()
        .filter_map(|edge| match body.edge_curve(edge) {
            Some(Curve::Arc(arc)) if tip_radius(arc.radius) && arc.axis.dot(axis).abs() > 0.99 => Some(arc),
            _ => None,
        })
        .collect();
    assert_eq!(tip_arcs.len(), 4);
    let mut tangencies = 0;
    for edge in body.edges().iter().filter(|edge| body.edge_curve(edge).is_none()) {
        let a = body.half_edges()[edge.half as usize];
        let b = body.half_edges()[a.twin as usize];
        let surface = |half: datum_brep::HalfEdge| body.faces()[body.loops()[half.loop_ix as usize].face as usize].surface;
        let (cylinder, plane) = match (surface(a), surface(b)) {
            (Surface::Cylinder(c), Surface::Plane(p)) | (Surface::Plane(p), Surface::Cylinder(c)) if c.convex && tip_radius(c.radius) => (c, p),
            _ => continue,
        };
        let v = body.point(a.origin) - cylinder.origin;
        let radial = v - cylinder.axis * v.dot(cylinder.axis);
        let cosine = radial.dot(plane.normal) / libm::sqrt(radial.dot(radial) * plane.normal.dot(plane.normal));
        close(cosine.abs(), 1.0);
        tangencies += 1;
    }
    assert_eq!(tangencies, 4);
    let blank = evaluation.results[graph.find("blank").unwrap() as usize].as_ref().unwrap();
    let datum_ops::Value::Flat(flat) = &**blank else { panic!("expected blank") };
    nose_cut_end(flat);
}

fn nose_cut_end(flat: &datum_ops::Flat) -> f64 {
    let cuts: Vec<_> = flat.pieces.iter().enumerate().filter(|(i, _)| !flat.outer.contains(i)).map(|(_, piece)| piece).collect();
    let [
        FlatPiece::Line(..),
        FlatPiece::Arc { center, radius: left, .. },
        FlatPiece::Line(..),
        FlatPiece::Arc { radius: right, .. },
        FlatPiece::Line(..),
    ] = cuts.as_slice()
    else {
        panic!("expected a five-piece open cut: {cuts:?}");
    };
    close(*left, 2.0);
    close(*right, 2.0);
    center.x + left
}

#[test]
fn nose_fillet_contour_moves_with_the_sheet_rule_and_keeps_its_radius() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("nose_fillet_rule_{}", std::process::id()));
    std::fs::create_dir_all(root.join("part")).unwrap();
    std::fs::write(root.join("datum-project.json"), "{}").unwrap();
    let mut session = Session::default();
    run(&mut session, "save", json!({"path": root.join("part/model.json")}));
    run(&mut session, "put_library", json!({"level": "material", "element": {"name": "Steel", "density": 7850}}));
    let model = serde_json::from_str(NOSE).unwrap();
    add_base(&mut session, &model);
    add_stamp(&mut session, &model);
    let original = nose_cut_end(&session.flat_of("stamp").unwrap());
    put_sheet_rule(&mut session, "Thin sheet", 0.75);
    run(&mut session, "set_part", json!({"body": "plate", "rule": "Thin sheet"}));
    let updated = nose_cut_end(&session.flat_of("stamp").unwrap());
    assert!((updated - original).abs() > 1e-9);
}

fn check_slot_cuts(session: &mut Session, model: &Value) {
    let reply = run(session, "add", model["features"][4].clone());
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let preview = session.flat_of("stamp").unwrap();
    let flat = session.flat_of("blank").unwrap();
    assert_eq!(flat.pieces, preview.pieces);
    assert_eq!(flat.ids, preview.ids);
    assert!(flat.bends.is_empty());
    assert_eq!(flat.outer.len(), 4);
    assert_eq!(flat.pieces.len(), 6);
    let cuts = flat_line_ends(session, "blank");
    assert_eq!(cuts.len(), 2);
    for x in [36.0, 44.0] {
        assert!(
            cuts.iter().any(|&[a, b]| {
                let [lo, hi] = [Vec2::new(x, 20.0), Vec2::new(x, 40.0)];
                (near(a, lo) && near(b, hi)) || (near(a, hi) && near(b, lo))
            }),
            "{cuts:?}"
        );
    }
}

#[test]
fn formed_slot_leaves_two_side_openings_and_joins_both_ends_to_the_plate() {
    let model: Value = serde_json::from_str(include_str!("../../../../tests/models/stamp-slot.json")).unwrap();
    let mut session = Session::default();
    add_base(&mut session, &model);
    let reply = add_stamp(&mut session, &model);
    assert_eq!(reply["failed"], json!([]), "{reply}");
    {
        let original = session.value("plate").unwrap().body().unwrap();
        let slot = session.value("stamp").unwrap().body().unwrap();
        slot.validate().unwrap();
        datum_brep::tessellate(slot).unwrap();
        datum_brep::step(&[slot], "formed slot", false).unwrap();

        // Both plate skins still exist, with an inner loop where the strip joins them.
        let pierced_skins = original
            .faces()
            .iter()
            .filter(|face| slot.faces().iter().position(|f| f.id == face.id).is_some_and(|i| slot.face_loops(i as datum_brep::Ix).count() == 2))
            .count();
        assert_eq!(pierced_skins, 2);
        let height = |up| {
            slot.faces()
                .iter()
                .filter_map(|f| f.surface.plane())
                .filter(|p| p.normal.z.signum() == up && p.normal.x == 0.0 && p.normal.y == 0.0)
                .map(|p| p.origin.z)
                .reduce(f64::max)
                .unwrap()
        };
        close(height(1.0) - height(-1.0), 1.0);
    }
    check_slot_cuts(&mut session, &model);
}

#[test]
fn a_thin_tongue_clears_the_independent_slot_in_its_working_position() {
    use datum_brep::BrepError;
    use datum_math::Rigid;
    use datum_ops::{BooleanKind, boolean};

    let mut tongue = model();
    tongue["features"][1]["thickness"] = json!(0.5);
    tongue["features"][3]["thickness"] = json!(0.5);
    let mut tongue_session = Session::default();
    add_base(&mut tongue_session, &tongue);
    add_stamp(&mut tongue_session, &tongue);
    let tongue = tongue_session.value("stamp").unwrap().body().unwrap();

    let mut slot: Value = serde_json::from_str(include_str!("../../../../tests/models/stamp-slot.json")).unwrap();
    slot["features"][2]["sketch"]["points"]["p1"][0] = json!(5.0);
    let mut slot_session = Session::default();
    add_base(&mut slot_session, &slot);
    add_stamp(&mut slot_session, &slot);
    let slot = slot_session.value("stamp").unwrap().body().unwrap();

    let intersection = |z| {
        let positioned = slot.transformed(&Rigid::translation(Vec3::new(45.3, 0.0, z)));
        boolean(datum_brep::TopoId::derive("slot.fit").finish(), BooleanKind::Intersection, None, &[tongue, &positioned])
    };
    // Check the working position and the two limits of a 0.1 mm vertical shift.
    for z in [1.8, 1.9, 2.0] {
        let result = intersection(z);
        assert!(matches!(&result, Err(BrepError::Degenerate(message)) if message == "the result is empty"), "{result:?}");
    }
    assert!(intersection(1.7).unwrap().volume() > 0.0);
}

#[test]
fn a_rounded_slot_uses_the_sheet_radius_at_all_four_bends() {
    let model: Value = serde_json::from_str(include_str!("../../../../tests/models/stamp-slot-rounded.json")).unwrap();
    for radius in [0.4, 0.6] {
        let mut model = model.clone();
        model["features"][3]["radius"] = json!(radius);
        let mut session = Session::default();
        add_base(&mut session, &model);
        let reply = add_stamp(&mut session, &model);
        assert_eq!(reply["failed"], json!([]), "{reply}");
        let body = session.value("stamp").unwrap().body().unwrap();
        body.validate().unwrap();
        datum_brep::tessellate(body).unwrap();
        datum_brep::step(&[body], "formed slot", false).unwrap();

        let cylinders: Vec<_> = body
            .faces()
            .iter()
            .filter_map(|f| match f.surface {
                Surface::Cylinder(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(cylinders.len(), 8);
        for inside in cylinders.iter().filter(|c| !c.convex) {
            close(inside.radius, radius);
            let outside = cylinders.iter().find(|c| c.convex && c.origin == inside.origin).unwrap();
            close(outside.radius, radius + 1.0);
        }
        assert_eq!(cylinders.iter().filter(|c| !c.convex).count(), 4);
        check_slot_cuts(&mut session, &model);
    }

    let mut too_tight = model;
    too_tight["features"][3]["radius"] = json!(1.1);
    let mut session = Session::default();
    add_base(&mut session, &too_tight);
    let reply = add_stamp(&mut session, &too_tight);
    assert!(reply.to_string().contains("the bends do not fit"), "{reply}");
}

#[test]
fn rounded_slot_rebuilds_with_the_open_projects_sheet_rule() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("slot_project_{}", std::process::id()));
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("datum-project.json"), r#"{"folders":{"library":"Библиотека"}}"#).unwrap();
    let path = root.join("stamp-slot-rounded.json");
    std::fs::write(&path, include_str!("../../../../tests/models/stamp-slot-rounded.json")).unwrap();

    let mut session = Session::default();
    run(&mut session, "open", json!({"path": path, "project": project}));
    run(&mut session, "put_library", json!({"level": "material", "element": {"name": "Steel", "density": 7850}}));
    let check = |session: &Session, thickness: f64, radius: f64| {
        let plate = session.value("plate").unwrap().body().unwrap();
        close(plate.volume(), 20_000.0 * thickness);
        let slot = session.value("stamp").unwrap().body().unwrap();
        slot.validate().unwrap();
        let bends: Vec<_> = slot
            .faces()
            .iter()
            .filter_map(|face| match face.surface {
                Surface::Cylinder(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(bends.len(), 8);
        for bend in bends {
            close(bend.radius, if bend.convex { radius + thickness } else { radius });
        }
        slot.hash()
    };

    let initial = check(&session, 1.0, 0.4);
    let flat = flat_line_ends(&mut session, "stamp");
    assert_eq!(flat.len(), 2);
    let rule = "Лист 0.5 мм";
    put_sheet_rule(&mut session, rule, 0.5);
    assert!(project.join("Библиотека/rule/Лист 0.5 мм.json").is_file());
    let reply = run(&mut session, "set_part", json!({"body": "plate", "rule": rule}));
    assert_eq!(reply["parts"][0]["rule"], rule);
    let thin = check(&session, 0.5, 0.5);
    assert_ne!(initial, thin);

    put_sheet_rule(&mut session, rule, 0.75);
    assert_ne!(thin, check(&session, 0.75, 0.75));
    assert_eq!(flat_line_ends(&mut session, "stamp"), flat);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn pocket_rounds_both_bends_at_each_corner_and_preserves_one_slit() {
    let model: Value = serde_json::from_str(include_str!("../../../../tests/models/stamp-pocket.json")).unwrap();
    let mut original_cut = None;
    for radius in [0.5, 0.75] {
        let mut model = model.clone();
        model["features"][3]["radius"] = json!(radius);
        let mut session = Session::default();
        let blank_volume = add_base(&mut session, &model);
        let reply = add_stamp(&mut session, &model);
        assert_eq!(reply["failed"], json!([]), "{reply}");
        let body = session.value("stamp").unwrap().body().unwrap();
        body.validate().unwrap();
        datum_brep::tessellate(body).unwrap();
        check_torus_tangencies(body);
        assert!(body.volume() > blank_volume, "{}", body.volume());

        let tori: Vec<_> = body
            .faces()
            .iter()
            .filter_map(|f| match f.surface {
                Surface::Torus(torus) => Some(torus),
                _ => None,
            })
            .collect();
        assert_eq!(tori.len(), 12);
        for inner in tori.iter().filter(|t| !t.convex) {
            close(inner.minor, radius);
            assert!(inner.major > 0.0);
            let outer = tori.iter().find(|t| t.convex && t.center == inner.center && t.major == inner.major).unwrap();
            close(outer.minor, radius + 0.5);
        }
        let step = datum_brep::step(&[body], "formed pocket", false).unwrap();
        assert_eq!(step.text.matches("TOROIDAL_SURFACE").count() + step.text.matches("SURFACE_OF_REVOLUTION").count(), 12);
        let slit = flat_line_ends(&mut session, "stamp");
        assert_eq!(slit.len(), 1);
        if let Some(original) = &original_cut {
            assert_eq!(&slit, original);
        }
        original_cut = Some(slit);
    }

    let mut model = model;
    model["features"][3]["radius"] = json!(1.5);
    let mut session = Session::default();
    add_base(&mut session, &model);
    let reply = add_stamp(&mut session, &model);
    assert!(reply.to_string().contains("room for both bends"), "{reply}");
}

fn check_torus_tangencies(body: &datum_brep::Body) {
    for edge in body.edges() {
        let half = body.half_edges()[edge.half as usize];
        let twin = body.half_edges()[half.twin as usize];
        let surfaces = [half, twin].map(|he| body.faces()[body.loops()[he.loop_ix as usize].face as usize].surface);
        if surfaces.iter().any(|s| matches!(s, Surface::Torus(_))) {
            for p in [half, twin].map(|he| body.point(he.origin)) {
                close(surfaces[0].normal_at(p).dot(surfaces[1].normal_at(p)), 1.0);
            }
        }
    }
}

#[test]
fn closed_emboss_uses_the_section_slope_and_leaves_the_blank_uncut() {
    let model: Value = serde_json::from_str(include_str!("../../../../tests/models/stamp-emboss.json")).unwrap();
    for (thickness, radius) in [(0.5, 0.5), (0.65, 0.75)] {
        let mut model = model.clone();
        model["features"][1]["thickness"] = json!(thickness);
        model["features"][3]["thickness"] = json!(thickness);
        model["features"][3]["radius"] = json!(radius);
        let mut session = Session::default();
        add_base(&mut session, &model);
        let reply = add_stamp(&mut session, &model);
        assert_eq!(reply["failed"], json!([]), "{reply}");
        let value = session.value("stamp").unwrap();
        assert!(value.has_stamp());
        let body = value.body().unwrap();
        body.validate().unwrap();
        datum_brep::tessellate(body).unwrap();
        check_torus_tangencies(body);
        close(body.bounds().1.z, thickness + 3.0);
        let torus_count = body.faces().iter().filter(|face| matches!(face.surface, Surface::Torus(_))).count();
        assert_eq!(torus_count, 20);
        for face in body.faces() {
            if let Surface::Cone(cone) = face.surface {
                close(cone.slope.abs(), 2.5 / 3.0);
            }
        }
        assert_eq!(body.faces().iter().filter(|face| matches!(face.surface, Surface::Cone(_))).count(), 10);
        datum_brep::step(&[body], "closed emboss", false).unwrap();
        assert!(flat_line_ends(&mut session, "stamp").is_empty());
    }
}
