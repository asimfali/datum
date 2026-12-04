//! A mirror of a part (D247): reflected, a new part; turned, a live copy of the same part to see
//! and to take geometry from, which follows the end of the part and takes part in nothing.
#![allow(clippy::unwrap_used, clippy::panic)] // helpers outside #[test] functions

use datum_model::Session;
use serde_json::{Value, json};

fn run(s: &mut Session, cmd: &str, p: Value) -> Value {
    s.execute(cmd, &p).unwrap_or_else(|e| panic!("{cmd}: {e}"))
}

fn volume(s: &mut Session, name: &str) -> f64 {
    run(s, "mass_properties", json!({"name": name}))["volume"].as_f64().unwrap()
}

fn centre(s: &mut Session, name: &str) -> [f64; 3] {
    let c = &run(s, "mass_properties", json!({"name": name}))["centroid"];
    [c[0].as_f64().unwrap(), c[1].as_f64().unwrap(), c[2].as_f64().unwrap()]
}

fn rectangle(x0: f64, y0: f64, x1: f64, y1: f64) -> Value {
    json!({"points": {"a": [x0, y0], "b": [x1, y0], "c": [x1, y1], "d": [x0, y1]},
        "lines": {"ab": {"from": "a", "to": "b"}, "bc": {"from": "b", "to": "c"}, "cd": {"from": "c", "to": "d"}, "da": {"from": "d", "to": "a"}}})
}

fn top_of(s: &mut Session, body: &str) -> String {
    run(s, "query_faces", json!({"name": body, "normal": [0, 0, 1]}))["faces"][0]["id"].as_str().unwrap().to_string()
}

/// A plate 100 × 40 × 10 at x 20…120, y 10…50: off every origin plane, so a mirror shows.
fn plate() -> Session {
    let mut s = Session::default();
    run(&mut s, "add", json!({"name": "outline", "op": "sketch", "sketch": rectangle(20.0, 10.0, 120.0, 50.0)}));
    run(&mut s, "extrude", json!({"name": "plate", "sketch": "outline", "mode": "new", "z1": 10}));
    s
}

/// A round hole through the part ending in `body`, feature `name`, at (x, y) on its top.
fn drill(s: &mut Session, name: &str, body: &str, x: f64, y: f64) {
    let top = top_of(s, body);
    let sketch = format!("{name}_sketch");
    let hole = json!({"points": {"h": [x, y]}, "circles": {"c": {"center": "h", "diameter": 10}}});
    run(s, "add", json!({"name": sketch, "op": "sketch", "inputs": [body], "face": top, "sketch": hole}));
    run(s, "extrude", json!({"name": name, "sketch": sketch, "mode": "cut", "through": true}));
}

fn feature(s: &mut Session, name: &str) -> Value {
    run(s, "inspect", json!({}))["features"].as_array().unwrap().iter().find(|f| f["name"] == name).unwrap().clone()
}

fn parts(s: &mut Session) -> Vec<String> {
    run(s, "levels", json!({}))["parts"].as_array().unwrap().iter().map(|p| p["part"].as_str().unwrap().to_string()).collect()
}

#[test]
fn a_mirrored_flange_follows_the_selected_group_and_its_edits() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/sheet_mirror_flange_group.json");
    let mut s = Session::default();
    let reply = run(&mut s, "open", json!({"path": path}));
    assert_eq!(reply["failed"], json!([]), "{reply}");
    run(&mut s, "remove", json!({"name": "blank"}));
    run(&mut s, "remove", json!({"name": "mirror1"}));

    let rejected = s.execute("mirror_cuts", &json!({"name": "mirror1", "body": "pattern1", "sources": ["flange1", "pattern1"], "auto": true}));
    assert!(rejected.unwrap_err().contains("consecutive"));
    let face = top_of(&mut s, "plate1");
    let blank = |s: &Session, name: &str| {
        let i = s.graph().find(name).unwrap() as usize;
        let body = s.evaluation().results[i].as_ref().unwrap().body().unwrap();
        datum_ops::unfold(body, &face, 0.44).unwrap()
    };
    let reply = run(&mut s, "mirror_cuts", json!({"name": "mirror1", "body": "pattern1", "sources": ["flange1"], "auto": true}));
    assert_eq!(reply["failed"], json!([]), "{reply}");
    assert_eq!(blank(&s, "mirror1").counts()[2], 4);
    run(&mut s, "remove", json!({"name": "mirror1"}));

    let reply =
        run(&mut s, "mirror_cuts", json!({"name": "mirror1", "body": "pattern1", "sources": ["pattern1", "flange1", "extrude1"], "auto": true}));
    assert_eq!(reply["failed"], json!([]), "{reply}");
    assert_eq!(parts(&mut s), ["plate1"]);
    let view = feature(&mut s, "mirror1");
    assert_eq!(view["inputs"], json!(["pattern1", "plate1", "flange1", "extrude1", "pattern1"]));
    assert_eq!(view["sources"], json!(["flange1", "extrude1", "pattern1"]));
    assert_eq!(view["auto"], true);
    let check_group = |s: &mut Session, radius: f64| {
        let plate = volume(s, "plate1");
        assert!((volume(s, "mirror1") - (2.0 * volume(s, "pattern1") - plate)).abs() < 1e-7);
        let flat = blank(s, "mirror1");
        let mut sides = [0; 2];
        for piece in &flat.pieces {
            if let datum_ops::FlatPiece::Circle { center, radius: actual } = piece {
                assert!((actual - radius).abs() < 1e-7);
                sides[usize::from(center.x > flat.size.x * 0.5)] += 1;
            }
        }
        assert_eq!(sides, [4, 4]);
    };
    check_group(&mut s, 4.0);
    let original = s.graph().find("mirror1").unwrap();
    run(&mut s, "mirror_cuts", json!({"name": "mirror1", "editing": true, "sources": ["flange1", "extrude1"], "auto": true}));
    assert_eq!(blank(&s, "mirror1").counts()[2], 5);
    run(&mut s, "mirror_cuts", json!({"name": "mirror1", "editing": true, "sources": ["pattern1", "flange1", "extrude1"], "auto": true}));
    assert_eq!(s.graph().find("mirror1"), Some(original));
    check_group(&mut s, 4.0);
    for (command, patch) in [
        ("edit", json!({"name": "flange1", "height": 24})),
        ("edit_sketch", json!({"name": "sketch2", "circles": {"c1": {"center": "p1", "diameter": 6}}})),
        ("edit", json!({"name": "pattern1", "step_y": -18})),
    ] {
        let hash = feature(&mut s, "mirror1")["status"]["hash"].clone();
        let reply = run(&mut s, command, patch);
        assert_eq!(reply["failed"], json!([]), "{reply}");
        assert_ne!(feature(&mut s, "mirror1")["status"]["hash"], hash);
    }
    check_group(&mut s, 3.0);

    run(&mut s, "remove", json!({"name": "mirror1"}));
    let y = run(&mut s, "mass_properties", json!({"name": "plate1"}))["max"][1].as_f64().unwrap();
    run(&mut s, "add", json!({"name": "midplane", "op": "plane", "base": "xz", "offset": -y / 2.0}));
    let reply = run(
        &mut s,
        "mirror_cuts",
        json!({"name": "mirror1", "body": "pattern1", "sources": ["extrude1", "pattern1", "flange1"], "support": "midplane"}),
    );
    assert_eq!(reply["failed"], json!([]), "{reply}");
    check_group(&mut s, 3.0);

    run(&mut s, "remove", json!({"name": "mirror1"}));
    run(&mut s, "edit", json!({"name": "midplane", "offset": -y / 4.0}));
    let reply = run(&mut s, "mirror_cuts", json!({"name": "mirror1", "body": "pattern1", "sources": ["flange1"], "support": "midplane"}));
    assert_eq!(reply["failed"][0]["feature"], "mirror1");
}

fn near(a: [f64; 3], b: [f64; 3]) {
    assert!(a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-9), "{a:?} is not {b:?}");
}

#[test]
fn a_body_mirror_can_change_to_an_earlier_work_plane() {
    let mut s = plate();
    run(&mut s, "add", json!({"name": "plane", "op": "plane", "base": "xy", "offset": 3}));
    run(&mut s, "add", json!({"name": "mirror1", "op": "mirror", "inputs": ["plate"], "base": "yz"}));
    near(centre(&mut s, "mirror1"), [-70.0, 30.0, 5.0]);
    let ix = s.graph().find("mirror1").unwrap();
    let id = s.graph().nodes()[ix as usize].id;
    let reply = run(&mut s, "edit", json!({"name": "mirror1", "inputs": ["plate", "plane"], "base": null, "face": null, "turn": null}));
    assert_eq!(reply["failed"], json!([]), "{reply}");
    assert_eq!(s.graph().nodes()[ix as usize].id, id);
    assert_eq!(feature(&mut s, "mirror1")["support"], "plane");
    near(centre(&mut s, "mirror1"), [70.0, 30.0, 1.0]);

    run(&mut s, "add", json!({"name": "later_plane", "op": "plane", "base": "xy", "offset": 4}));
    let before = s.inspect();
    let err = s.execute("edit", &json!({"name": "mirror1", "inputs": ["plate", "later_plane"]})).unwrap_err();
    assert!(err.contains("mirror1"), "{err}");
    assert_eq!(s.inspect(), before);
}

#[test]
fn a_turn_goes_about_the_chosen_axis_of_the_plane() {
    // XZ has its X along world X, its Y along world Z and its normal along -Y.
    for (axis, at) in [("x", [70.0, -30.0, -5.0]), ("y", [-70.0, -30.0, 5.0]), ("normal", [-70.0, 30.0, -5.0])] {
        let mut s = plate();
        run(&mut s, "add", json!({"name": "copy", "op": "mirror", "inputs": ["plate"], "base": "xz", "turn": axis}));
        near(centre(&mut s, "copy"), at);
    }
}

#[test]
fn a_reflection_is_a_new_part_on_the_other_side() {
    let mut s = plate();
    drill(&mut s, "hole", "plate", 40.0, 20.0);
    run(&mut s, "add", json!({"name": "other", "op": "mirror", "inputs": ["hole"], "base": "yz"}));
    assert_eq!(parts(&mut s), ["plate", "other"]);
    let (v, c) = (volume(&mut s, "hole"), centre(&mut s, "hole"));
    assert!((volume(&mut s, "other") - v).abs() < 1e-6 * v);
    near(centre(&mut s, "other"), [-c[0], c[1], c[2]]);
}

#[test]
fn across_a_work_plane_and_a_face() {
    let mut s = plate();
    run(&mut s, "add", json!({"name": "wall", "op": "plane", "base": "yz", "offset": 200}));
    run(&mut s, "add", json!({"name": "by_plane", "op": "mirror", "inputs": ["plate", "wall"]}));
    near(centre(&mut s, "by_plane"), [330.0, 30.0, 5.0]);
    let top = top_of(&mut s, "plate");
    run(&mut s, "add", json!({"name": "by_face", "op": "mirror", "inputs": ["plate"], "face": top}));
    near(centre(&mut s, "by_face"), [70.0, 30.0, 15.0]);
}

#[test]
fn a_mirror_goes_across_one_thing() {
    let mut s = plate();
    assert!(s.execute("add", &json!({"name": "m", "op": "mirror", "inputs": ["plate"]})).is_err_or_failed());
}

trait Refused {
    fn is_err_or_failed(&self) -> bool;
}

impl Refused for Result<Value, String> {
    fn is_err_or_failed(&self) -> bool {
        self.as_ref().map_or(true, |r| r["failed"].as_array().is_some_and(|f| !f.is_empty()))
    }
}

#[test]
fn the_part_mirrored_stays_and_the_copy_is_no_part() {
    let mut s = plate();
    run(&mut s, "add", json!({"name": "copy", "op": "mirror", "inputs": ["plate"], "base": "xz", "turn": "y"}));
    assert_eq!(parts(&mut s), ["plate"]);
    assert!(volume(&mut s, "plate") > 0.0);
}

#[test]
fn a_copy_follows_the_end_of_its_part() {
    let mut s = plate();
    run(&mut s, "add", json!({"name": "copy", "op": "mirror", "inputs": ["plate"], "base": "xz", "turn": "y"}));
    drill(&mut s, "hole", "plate", 40.0, 20.0);
    assert_eq!(feature(&mut s, "copy")["inputs"], json!(["hole"]));
    let (v, c) = (volume(&mut s, "hole"), centre(&mut s, "hole"));
    assert!((volume(&mut s, "copy") - v).abs() < 1e-6 * v, "the hole reaches the copy");
    near(centre(&mut s, "copy"), [-c[0], -c[1], c[2]]);
    // Added again: further on.
    drill(&mut s, "hole2", "hole", 100.0, 40.0);
    assert_eq!(feature(&mut s, "copy")["inputs"], json!(["hole2"]));
    let v = volume(&mut s, "hole2");
    assert!((volume(&mut s, "copy") - v).abs() < 1e-6 * v);
}

#[test]
fn a_copy_following_its_part_is_no_change_of_shape_to_warn_of() {
    let mut s = plate();
    run(&mut s, "add", json!({"name": "copy", "op": "mirror", "inputs": ["plate"], "base": "xz", "turn": "y"}));
    let top = top_of(&mut s, "plate");
    let hole = json!({"points": {"h": [40, 20]}, "circles": {"c": {"center": "h", "diameter": 10}}});
    run(&mut s, "add", json!({"name": "s", "op": "sketch", "inputs": ["plate"], "face": top, "sketch": hole}));
    let reply = run(&mut s, "extrude", json!({"name": "hole", "sketch": "s", "mode": "cut", "through": true}));
    assert!(reply.get("shape_changed").is_none(), "{reply}");
}

#[test]
fn a_copy_goes_back_with_the_end_of_its_part() {
    let mut s = plate();
    run(&mut s, "add", json!({"name": "copy", "op": "mirror", "inputs": ["plate"], "base": "xz", "turn": "y"}));
    drill(&mut s, "hole", "plate", 40.0, 20.0);
    run(&mut s, "remove", json!({"name": "hole"}));
    assert_eq!(feature(&mut s, "copy")["inputs"], json!(["plate"]));
    let v = volume(&mut s, "plate");
    assert!((volume(&mut s, "copy") - v).abs() < 1e-6 * v);
}

#[test]
fn undo_takes_a_copy_back_too() {
    let mut s = plate();
    run(&mut s, "add", json!({"name": "copy", "op": "mirror", "inputs": ["plate"], "base": "xz", "turn": "y"}));
    let before = volume(&mut s, "copy");
    drill(&mut s, "hole", "plate", 40.0, 20.0);
    run(&mut s, "undo", json!({}));
    run(&mut s, "undo", json!({}));
    assert_eq!(feature(&mut s, "copy")["inputs"], json!(["plate"]));
    assert!((volume(&mut s, "copy") - before).abs() < 1e-9);
}

#[test]
fn a_copy_takes_part_in_no_operation() {
    let mut s = plate();
    run(&mut s, "add", json!({"name": "copy", "op": "mirror", "inputs": ["plate"], "base": "xz", "turn": "y"}));
    run(&mut s, "add", json!({"name": "tool", "op": "sketch", "sketch": rectangle(-100.0, -40.0, -60.0, -20.0)}));
    let why = s.execute("add", &json!({"name": "stuck", "op": "extrude", "mode": "join", "inputs": ["copy", "tool"], "z1": 5})).unwrap_err();
    assert!(why.contains("turned copy"), "{why}");
    let why = s.execute("extrude", &json!({"name": "stuck", "sketch": "tool", "mode": "join", "body": "copy", "z1": 5})).unwrap_err();
    assert!(why.contains("no body"), "{why}");
    let why = s.execute("add", &json!({"name": "again", "op": "mirror", "inputs": ["copy"], "base": "yz"})).unwrap_err();
    assert!(why.contains("turned copy"), "{why}");
}

#[test]
fn an_extrusion_that_meets_only_a_copy_has_nothing_to_join() {
    let mut s = plate();
    run(&mut s, "add", json!({"name": "copy", "op": "mirror", "inputs": ["plate"], "base": "xz", "turn": "y"}));
    run(&mut s, "add", json!({"name": "tool", "op": "sketch", "sketch": rectangle(-100.0, -40.0, -60.0, -20.0)}));
    let why = s.execute("extrude", &json!({"name": "stuck", "sketch": "tool", "mode": "join", "z1": 5})).unwrap_err();
    assert!(why.contains("meets no body"), "{why}");
}

#[test]
fn a_neighbour_is_made_from_a_copy_and_follows_it() {
    let mut s = plate();
    run(&mut s, "add", json!({"name": "copy", "op": "mirror", "inputs": ["plate"], "base": "xz", "turn": "y"}));
    let top = top_of(&mut s, "copy");
    run(&mut s, "add", json!({"name": "on_copy", "op": "sketch", "inputs": ["copy"], "face": top, "sketch": rectangle(-100.0, -40.0, -60.0, -20.0)}));
    run(&mut s, "extrude", json!({"name": "neighbour", "sketch": "on_copy", "mode": "new", "z1": 3}));
    assert_eq!(parts(&mut s), ["plate", "neighbour"]);
    // The plate grows; its copy goes after the growth, the neighbour still stands on the copy.
    drill(&mut s, "hole", "plate", 40.0, 20.0);
    let names: Vec<String> =
        run(&mut s, "inspect", json!({}))["features"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap().to_string()).collect();
    let at = |n: &str| names.iter().position(|x| x == n).unwrap();
    assert!(at("hole") < at("copy") && at("copy") < at("on_copy") && at("on_copy") < at("neighbour"), "{names:?}");
    assert!(run(&mut s, "inspect", json!({}))["failed"].as_array().is_none_or(Vec::is_empty));
    assert!(volume(&mut s, "neighbour") > 0.0);
}

#[test]
fn a_part_cannot_stand_on_its_own_copy() {
    let mut s = plate();
    run(&mut s, "add", json!({"name": "copy", "op": "mirror", "inputs": ["plate"], "base": "xz", "turn": "y"}));
    let top = top_of(&mut s, "plate");
    let hole = json!({"points": {"h": [40, 20]}, "circles": {"c": {"center": "h", "diameter": 10}}});
    run(&mut s, "add", json!({"name": "s", "op": "sketch", "inputs": ["plate", "copy"], "face": top, "sketch": hole}));
    let before = feature(&mut s, "copy");
    let why = s.execute("extrude", &json!({"name": "hole", "sketch": "s", "mode": "cut", "through": true})).unwrap_err();
    assert!(why.contains("own copy"), "{why}");
    assert_eq!(feature(&mut s, "copy"), before, "the model is as it was");
}

#[test]
fn a_reflected_part_follows_and_goes_on_by_itself() {
    let mut s = plate();
    run(&mut s, "add", json!({"name": "other", "op": "mirror", "inputs": ["plate"], "base": "yz"}));
    drill(&mut s, "only_other", "other", -40.0, 20.0);
    drill(&mut s, "hole", "plate", 100.0, 40.0);
    assert_eq!(feature(&mut s, "other")["inputs"], json!(["hole"]));
    let v = volume(&mut s, "hole");
    assert!(volume(&mut s, "only_other") < v, "its own hole and the plate's");
    assert_eq!(parts(&mut s), ["plate", "other"]);
}

#[test]
fn a_copy_is_turned_into_a_reflection_and_back() {
    let mut s = plate();
    run(&mut s, "add", json!({"name": "m", "op": "mirror", "inputs": ["plate"], "base": "xz", "turn": "y"}));
    run(&mut s, "edit", json!({"name": "m", "turn": null}));
    assert_eq!(parts(&mut s), ["plate", "m"]);
    near(centre(&mut s, "m"), [70.0, -30.0, 5.0]);
    run(&mut s, "edit", json!({"name": "m", "turn": "normal"}));
    assert_eq!(parts(&mut s), ["plate"]);
    // A reflection something is built on cannot become a copy.
    run(&mut s, "edit", json!({"name": "m", "turn": null}));
    drill(&mut s, "own", "m", 40.0, -30.0);
    let why = s.execute("edit", &json!({"name": "m", "turn": "y"})).unwrap_err();
    assert!(why.contains("turned copy"), "{why}");
}

#[test]
fn a_reflected_cylinder_keeps_its_volume() {
    let mut s = Session::default();
    let round = json!({"points": {"h": [30, 25]}, "circles": {"c": {"center": "h", "diameter": 20}}});
    run(&mut s, "add", json!({"name": "o", "op": "sketch", "sketch": round}));
    run(&mut s, "extrude", json!({"name": "pin", "sketch": "o", "mode": "new", "z1": 15}));
    run(&mut s, "add", json!({"name": "other", "op": "mirror", "inputs": ["pin"], "base": "xz"}));
    let v = volume(&mut s, "pin");
    assert!((volume(&mut s, "other") - v).abs() < 1e-6 * v);
    near(centre(&mut s, "other"), [30.0, -25.0, 7.5]);
}

#[test]
fn a_copy_is_not_exported() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("mirror_step");
    std::fs::create_dir_all(&root).unwrap();
    let (mut s, mut alone) = (plate(), plate());
    run(&mut s, "add", json!({"name": "copy", "op": "mirror", "inputs": ["plate"], "base": "xz", "turn": "y"}));
    let (a, b) = (root.join("with.step"), root.join("alone.step"));
    run(&mut s, "export_step", json!({"path": a}));
    run(&mut alone, "export_step", json!({"path": b}));
    let solids = |p: &std::path::Path| std::fs::read_to_string(p).unwrap().matches("MANIFOLD_SOLID_BREP").count();
    assert_eq!((solids(&a), solids(&b)), (1, 1));
}

/// A session in a project with the sheet rule `Лист` (thickness 2, radius `t`), and a plate of it
/// 100 × 40 at x 20…120 with a flange on one long side.
fn sheet(name: &str) -> Session {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("part")).unwrap();
    std::fs::write(root.join("datum-project.json"), "{}").unwrap();
    let mut s = Session::default();
    run(&mut s, "save", json!({"path": root.join("part/sheet.json")}));
    run(&mut s, "put_library", json!({"level": "material", "element": {"name": "Сталь", "density": 7850}}));
    let rule = json!({"name": "Лист", "kind": "sheet", "material": "Сталь", "thickness": 2, "radius": "t", "k_factor": 0.4});
    run(&mut s, "put_library", json!({"level": "rule", "element": rule}));
    run(&mut s, "add", json!({"name": "outline", "op": "sketch", "sketch": rectangle(20.0, 10.0, 120.0, 50.0)}));
    run(&mut s, "plate", json!({"name": "plate", "sketch": "outline", "rule": "Лист"}));
    let edges = run(&mut s, "query_edges", json!({"name": "plate"}));
    let long = edges["edges"].as_array().unwrap().iter().find(|e| {
        let (a, b) = (&e["from"]["point"], &e["to"]["point"]);
        a[1] == 50.0 && b[1] == 50.0 && a[2] == b[2] && a[2] == 2.0
    });
    let edge = long.unwrap_or_else(|| panic!("no long edge in {edges}"))["id"].as_str().unwrap().to_string();
    run(&mut s, "add", json!({"name": "wall", "op": "flange", "inputs": ["plate"], "edges": [edge], "height": 20, "radius": 2}));
    s
}

fn flats(s: &mut Session) -> Vec<(String, f64, f64)> {
    let list = run(s, "flats", json!({}));
    list["flats"]
        .as_array()
        .unwrap_or_else(|| panic!("{list}"))
        .iter()
        .map(|f| (f["feature"].as_str().unwrap().to_string(), f["width"].as_f64().unwrap_or(0.0), f["height"].as_f64().unwrap_or(0.0)))
        .collect()
}

#[test]
fn a_reflected_sheet_has_a_blank_of_the_same_size_and_a_copy_has_none() {
    let mut s = sheet("mirror_sheet");
    let alone = flats(&mut s);
    assert_eq!(alone.len(), 1, "{alone:?}");
    run(&mut s, "add", json!({"name": "copy", "op": "mirror", "inputs": ["wall"], "base": "xz", "turn": "y"}));
    assert_eq!(flats(&mut s).len(), 1, "a copy is no part: no blank");
    run(&mut s, "add", json!({"name": "other", "op": "mirror", "inputs": ["wall"], "base": "yz"}));
    let both = flats(&mut s);
    assert_eq!(both.len(), 2, "{both:?}");
    assert!((both[1].1 - alone[0].1).abs() < 1e-6 && (both[1].2 - alone[0].2).abs() < 1e-6, "{both:?} {alone:?}");
    assert_eq!(run(&mut s, "product", json!({}))["parts"].as_array().unwrap().len(), 2);
}

#[test]
fn a_reflected_sheet_is_sheet_metal_by_the_rule_of_what_it_mirrors() {
    let mut s = sheet("mirror_sheet_rule");
    run(&mut s, "add", json!({"name": "other", "op": "mirror", "inputs": ["wall"], "base": "yz"}));
    let flat = run(&mut s, "flats", json!({}));
    let other = flat["flats"].as_array().unwrap().iter().find(|f| f["feature"] == "other").unwrap();
    assert_eq!(other["k_factor"], 0.4, "{other}");
}

#[test]
fn a_reflected_sheet_with_a_cut_on_its_blank_only_says_so() {
    let mut s = sheet("mirror_sheet_blank");
    let hole = json!({"points": {"h": [40, 20]}, "circles": {"c": {"center": "h", "diameter": 10}}});
    run(&mut s, "add", json!({"name": "on_blank", "op": "sketch", "inputs": ["wall"], "flat": "front", "k_factor": 0.4, "sketch": hole}));
    run(
        &mut s,
        "add",
        json!({"name": "tech", "op": "extrude", "inputs": ["wall", "on_blank"], "mode": "cut", "through": true, "wall": true, "blank_only": true}),
    );
    run(&mut s, "add", json!({"name": "other", "op": "mirror", "inputs": ["tech"], "base": "yz"}));
    let flat = run(&mut s, "flats", json!({}));
    let other = flat["flats"].as_array().unwrap().iter().find(|f| f["feature"] == "other").unwrap();
    assert!(other["error"].as_str().is_some_and(|e| e.contains("on its blank")), "{other}");
}

fn sheet_with_mirror() -> Session {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/mirror_sheet_cuts.json");
    let mut s = Session::default();
    run(&mut s, "open", json!({"path": path}));
    run(&mut s, "remove", json!({"name": "flat"}));
    s
}

fn sheet_with_cut() -> Session {
    let mut s = sheet_with_mirror();
    run(&mut s, "remove", json!({"name": "mirror1"}));
    s
}

fn sheet_with_two_cuts() -> Session {
    let mut s = sheet_with_cut();
    let face = feature(&mut s, "sketch3")["face"].clone();
    run(&mut s, "edit_sketch", json!({"name": "sketch3", "points": {"p1": [-30, -12]}}));
    run(
        &mut s,
        "add",
        json!({"name": "second_sketch", "op": "sketch", "inputs": ["extrude1"], "face": face,
            "sketch": {"points": {"p": [-20, 12]}, "circles": {"c": {"center": "p", "diameter": 4}}}}),
    );
    run(
        &mut s,
        "add",
        json!({"name": "second_cut", "op": "extrude", "inputs": ["extrude1", "second_sketch"], "mode": "cut", "through": true, "wall": true}),
    );
    s
}

#[test]
fn an_existing_grid_can_change_its_sources_without_changing_its_place_in_history() {
    let mut s = sheet_with_two_cuts();
    let face = feature(&mut s, "sketch3")["face"].clone();
    let initial = json!({"name": "grid", "sources": ["extrude1"], "count_x": 2, "count_y": 1, "step_x": 10, "step_y": 0});
    let reply = run(&mut s, "pattern_cuts", initial);
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let ix = s.graph().find("grid").unwrap();
    let id = s.graph().nodes()[ix as usize].id;
    run(
        &mut s,
        "add",
        json!({"name": "later_sketch", "op": "sketch", "inputs": ["grid"], "face": face,
            "sketch": {"points": {"p": [18, 0]}, "circles": {"c": {"center": "p", "diameter": 4}}}}),
    );
    run(
        &mut s,
        "add",
        json!({"name": "later_cut", "op": "extrude", "inputs": ["grid", "later_sketch"], "mode": "cut", "through": true, "wall": true}),
    );
    let edit = json!({"name": "grid", "editing": true, "sources": ["second_cut"], "count_x": 2, "count_y": 1, "step_x": 10, "step_y": 0});
    let reply = run(&mut s, "pattern_cuts", edit.clone());
    assert_eq!(reply["failed"], json!([]), "{reply}");
    assert_eq!(s.graph().find("grid"), Some(ix));
    assert_eq!(s.graph().nodes()[ix as usize].id, id);
    let view = feature(&mut s, "grid");
    assert_eq!(view["inputs"], json!(["second_cut", "second_cut", "second_sketch"]));
    assert_eq!(view["body"], "second_cut");
    assert_eq!(view["sources"], json!(["second_cut"]));
    assert_eq!(feature(&mut s, "later_cut")["inputs"][0], "grid");
    let before = s.inspect();
    for (key, value) in [("sources", json!(["later_cut"])), ("body", json!("extrude1")), ("step_x", json!(0))] {
        let mut invalid = edit.clone();
        invalid[key] = value;
        assert!(s.execute("pattern_cuts", &invalid).is_err(), "{invalid}");
        assert_eq!(s.inspect(), before);
    }
}

#[test]
fn a_cut_mirror_can_change_sources_and_its_plane_without_changing_its_body() {
    let mut s = sheet_with_two_cuts();
    run(&mut s, "add", json!({"name": "midplane", "op": "plane", "base": "xz"}));
    let initial = json!({"name": "mirror1", "body": "second_cut", "sources": ["extrude1"], "base": "yz"});
    let reply = run(&mut s, "mirror_cuts", initial);
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let ix = s.graph().find("mirror1").unwrap();
    let id = s.graph().nodes()[ix as usize].id;
    run(&mut s, "add", json!({"name": "later_plane", "op": "plane", "base": "xz"}));
    let edit = json!({"name": "mirror1", "editing": true, "sources": ["second_cut"], "support": "midplane"});
    let reply = run(&mut s, "mirror_cuts", edit.clone());
    assert_eq!(reply["failed"], json!([]), "{reply}");
    assert_eq!(s.graph().find("mirror1"), Some(ix));
    assert_eq!(s.graph().nodes()[ix as usize].id, id);
    let view = feature(&mut s, "mirror1");
    assert_eq!(view["inputs"], json!(["second_cut", "second_cut", "extrude1", "second_sketch", "midplane"]));
    assert_eq!(view["sources"], json!(["second_cut"]));
    assert_eq!(view["support"], "midplane");
    assert_eq!(view["body"], "second_cut");
    assert_eq!(view["base"], Value::Null);
    let before = s.inspect();
    for (key, value) in [("support", json!("later_plane")), ("sources", json!(["mirror1"]))] {
        let mut invalid = edit.clone();
        invalid[key] = value;
        assert!(s.execute("mirror_cuts", &invalid).is_err(), "{invalid}");
        assert_eq!(s.inspect(), before);
    }
}

#[test]
fn a_sheet_cut_pattern_uses_a_parameter_and_follows_its_source_sketch() {
    let mut s = sheet_with_cut();
    run(&mut s, "edit_sketch", json!({"name": "sketch3", "points": {"p1": [0, 0]}}));
    run(&mut s, "set_parameter", json!({"name": "pitch", "value": 10}));
    let reply = run(
        &mut s,
        "pattern_cuts",
        json!({"name": "pattern1", "sources": ["extrude1", "extrude1"], "count_x": 2, "count_y": 2, "step_x": "pitch", "step_y": 12}),
    );
    assert_eq!(reply["failed"], json!([]), "{reply}");
    assert_eq!(parts(&mut s), ["plate1"]);
    assert_eq!(feature(&mut s, "pattern1")["inputs"], json!(["extrude1", "extrude1", "sketch3"]));
    let difference = |s: &mut Session| volume(s, "plate1") - volume(s, "pattern1");
    assert!((difference(&mut s) - 72.0 * std::f64::consts::PI).abs() < 1e-7);

    let original_hash = feature(&mut s, "pattern1")["status"]["hash"].clone();
    run(&mut s, "set_parameter", json!({"name": "pitch", "value": 11}));
    assert_ne!(feature(&mut s, "pattern1")["status"]["hash"], original_hash);
    run(&mut s, "edit_sketch", json!({"name": "sketch3", "circles": {"c1": {"center": "p1", "diameter": 8}}}));
    assert!((difference(&mut s) - 128.0 * std::f64::consts::PI).abs() < 1e-7);
    run(&mut s, "edit", json!({"name": "extrude1", "profiles": ["c1"]}));
    run(&mut s, "edit_sketch", json!({"name": "sketch3", "points": {"p2": [4, -5]}, "circles": {"c2": {"center": "p2", "diameter": 4}}}));
    run(&mut s, "edit", json!({"name": "extrude1", "profiles": ["c2"]}));
    assert!((difference(&mut s) - 32.0 * std::f64::consts::PI).abs() < 1e-7);
}

#[test]
fn a_grid_repeats_all_selected_cuts_as_one_cell() {
    let mut s = sheet_with_cut();
    let face = feature(&mut s, "sketch3")["face"].as_str().unwrap().to_string();
    run(&mut s, "edit_sketch", json!({"name": "sketch3", "points": {"p1": [0, -12]}}));
    run(
        &mut s,
        "add",
        json!({"name": "second_sketch", "op": "sketch", "inputs": ["extrude1"], "face": face,
            "sketch": {"points": {"p": [0, 12]}, "circles": {"c": {"center": "p", "diameter": 4}}}}),
    );
    run(
        &mut s,
        "add",
        json!({"name": "second_cut", "op": "extrude", "inputs": ["extrude1", "second_sketch"], "mode": "cut", "through": true, "wall": true}),
    );
    let reply = run(
        &mut s,
        "pattern_cuts",
        json!({"name": "grid", "body": "second_cut", "sources": ["second_cut", "extrude1"],
            "count_x": 2, "count_y": 1, "step_x": 15, "step_y": 0}),
    );
    assert_eq!(reply["failed"], json!([]), "{reply}");
    assert_eq!(feature(&mut s, "grid")["inputs"], json!(["second_cut", "extrude1", "sketch3", "second_cut", "second_sketch"]));
    let node = s.graph().find("grid").unwrap() as usize;
    let body = s.evaluation().results[node].as_ref().unwrap().body().unwrap();
    assert_eq!(datum_ops::unfold(body, &face, 0.44).unwrap().counts()[2], 4);
}

#[test]
fn a_grid_repeats_the_reflected_cut_of_a_mirror() {
    let mut s = sheet_with_mirror();
    let face = feature(&mut s, "sketch3")["face"].as_str().unwrap().to_string();
    run(&mut s, "edit_sketch", json!({"name": "sketch3", "points": {"p1": [-22, 0]}}));
    let reply = run(&mut s, "pattern_cuts", json!({"name": "grid", "sources": ["mirror1"], "count_x": 1, "count_y": 2, "step_x": 0, "step_y": 12}));
    assert_eq!(reply["failed"], json!([]), "{reply}");
    assert_eq!(feature(&mut s, "grid")["inputs"], json!(["mirror1", "mirror1", "sketch3"]));
    let node = s.graph().find("grid").unwrap() as usize;
    let body = s.evaluation().results[node].as_ref().unwrap().body().unwrap();
    let flat = datum_ops::unfold(body, &face, 0.44).unwrap();
    assert_eq!(flat.counts()[2], 3);
    let [o, u, v, _] = flat.frame.unwrap();
    assert!(flat.pieces.iter().any(|piece| {
        let datum_ops::FlatPiece::Circle { center, .. } = piece else { return false };
        let world = o + u * center.x + v * center.y;
        (world.x - 22.0).abs() < 1e-8 && (world.y - 12.0).abs() < 1e-8
    }));
}

#[test]
fn a_grid_repeats_a_sheet_addition() {
    let mut s = sheet_with_cut();
    let face = feature(&mut s, "sketch3")["face"].as_str().unwrap().to_string();
    let reply = run(
        &mut s,
        "add",
        json!({"name": "tab_sketch", "op": "sketch", "inputs": ["extrude1"], "face": face, "sketch": rectangle(-42.0, -4.0, -36.0, 4.0)}),
    );
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let reply = run(
        &mut s,
        "add",
        json!({"name": "tab", "op": "extrude", "inputs": ["extrude1", "tab_sketch"], "mode": "join", "through": true, "wall": true}),
    );
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let reply = run(&mut s, "pattern_cuts", json!({"name": "grid", "sources": ["tab"], "count_x": 1, "count_y": 2, "step_x": 0, "step_y": 14}));
    assert_eq!(reply["failed"], json!([]), "{reply}");
    assert_eq!(feature(&mut s, "grid")["inputs"], json!(["tab", "tab", "tab_sketch"]));
    let original = volume(&mut s, "tab") - volume(&mut s, "extrude1");
    assert!((original - 32.0).abs() < 1e-7);
    assert!((volume(&mut s, "grid") - volume(&mut s, "tab") - original).abs() < 1e-7);
}

#[test]
fn a_grid_grows_the_sheet_across_bends_and_develops_the_full_tabs() {
    use datum_brep::{Body, Surface};
    use datum_ops::{Flat, FlatPiece};

    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/sheet_pattern_join_bends.json");
    let mut s = Session::default();
    let reply = run(&mut s, "open", json!({"path": path}));
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let face = feature(&mut s, "sketch2")["face"].as_str().unwrap().to_string();
    fn body<'a>(s: &'a Session, name: &str) -> &'a Body {
        let node = s.graph().find(name).unwrap() as usize;
        s.evaluation().results[node].as_ref().unwrap().body().unwrap()
    }
    let reaches_past_the_bend_edge = |body: &Body| {
        body.faces().iter().any(|face| {
            matches!(face.surface, Surface::Cylinder(_))
                && body.loop_half_edges(face.first_loop).any(|h| body.point(body.half_edges()[h as usize].origin).z > 20.0 + 1e-7)
        })
    };
    let area = |flat: &Flat| {
        assert!(flat.pieces[flat.outer.clone()].iter().all(|piece| matches!(piece, FlatPiece::Line(..))));
        flat.ends[flat.outer.clone()].iter().map(|[a, b]| a.x * b.y - a.y * b.x).sum::<f64>().abs() * 0.5
    };
    let base = body(&s, "sheet1");
    let original = body(&s, "extrude1");
    assert!(!reaches_past_the_bend_edge(original));
    let blank_area = area(&datum_ops::unfold(base, &face, 0.44).unwrap());
    let tab_area = area(&datum_ops::unfold(original, &face, 0.44).unwrap()) - blank_area;
    assert!(tab_area > 0.0);
    let expected = blank_area + 4.0 * tab_area;
    let assert_grid = |s: &Session| {
        assert!(reaches_past_the_bend_edge(body(s, "grid")));
        let node = s.graph().find("blank").unwrap() as usize;
        let flat = s.evaluation().results[node].as_ref().unwrap().flat().unwrap();
        let actual = area(flat);
        assert!((actual - expected).abs() < 1e-7, "expected {expected}, got {actual}");
    };
    assert_grid(&s);
    let reply = run(&mut s, "edit", json!({"name": "grid", "step_x": -12}));
    assert_eq!(reply["failed"], json!([]), "{reply}");
    assert_grid(&s);

    // The join and the grid both extend the cylindrical strip when the profile crosses a tangent line.
    run(
        &mut s,
        "add",
        json!({"name": "across_bend", "op": "sketch", "inputs": ["sheet1"], "face": face, "k_factor": 0.44,
            "sketch": rectangle(20.0, -66.0, 29.0, -59.0)}),
    );
    let reply = run(
        &mut s,
        "add",
        json!({"name": "single_join", "op": "extrude", "inputs": ["sheet1", "across_bend"],
            "mode": "join", "through": true, "wall": true}),
    );
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let single = body(&s, "single_join");
    assert!(reaches_past_the_bend_edge(single));
    let single_area = area(&datum_ops::unfold(single, &face, 0.44).unwrap());
    assert!((single_area - blank_area - 63.0).abs() < 1e-7);
}

#[test]
fn a_grid_cut_crosses_a_bend_and_keeps_its_ids_when_expanded() {
    use std::collections::BTreeSet;

    use datum_brep::Surface;
    use datum_ops::FlatPiece;

    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/sheet_pattern_cuts.json");
    let mut s = Session::default();
    let reply = run(&mut s, "open", json!({"path": path}));
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let circles = |s: &Session| {
        let node = s.graph().find("blank").unwrap() as usize;
        let blank = s.evaluation().results[node].as_ref().unwrap().flat().unwrap();
        blank
            .pieces
            .iter()
            .zip(&blank.ids)
            .filter_map(|(piece, &id)| matches!(piece, FlatPiece::Circle { .. }).then_some(id))
            .collect::<BTreeSet<_>>()
    };
    let bend_walls = |s: &Session, feature| {
        let node = s.graph().find(feature).unwrap() as usize;
        let body = s.evaluation().results[node].as_ref().unwrap().body().unwrap();
        body.faces().iter().filter_map(|face| matches!(face.surface, Surface::Wall(_)).then_some(face.id)).collect::<BTreeSet<_>>()
    };
    assert!(bend_walls(&s, "punched").is_empty());
    let full_circles = circles(&s);
    assert_eq!(full_circles.len(), 6);
    let full_bend_walls = bend_walls(&s, "grid");
    let blank = s.graph().find("blank").unwrap() as usize;
    let flat = s.evaluation().results[blank].as_ref().unwrap().flat().unwrap();
    assert!(!full_bend_walls.is_empty(), "pieces {:?}, bends {:?}", flat.pieces, flat.bends);

    let reply = run(&mut s, "edit", json!({"name": "grid", "count_y": 1}));
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let row_circles = circles(&s);
    let row_bend_walls = bend_walls(&s, "grid");
    assert_eq!(row_circles.len(), 3);
    assert!(!row_bend_walls.is_empty());

    let reply = run(&mut s, "edit", json!({"name": "grid", "count_y": 2}));
    assert_eq!(reply["failed"], json!([]), "{reply}");
    assert_eq!(circles(&s), full_circles);
    assert_eq!(bend_walls(&s, "grid"), full_bend_walls);
    assert!(row_circles.is_subset(&full_circles));
    assert!(row_bend_walls.is_subset(&full_bend_walls));
}

#[test]
fn a_mirrored_sheet_cut_updates_the_blank_and_follows_the_source() {
    let mut s = sheet_with_cut();
    run(&mut s, "add", json!({"name": "symmetry", "op": "plane", "base": "yz"}));
    let reply = run(
        &mut s,
        "mirror_cuts",
        json!({
            "name": "mirror1", "body": "extrude1", "sources": ["extrude1"], "support": "symmetry"
        }),
    );
    assert_eq!(reply["failed"], json!([]), "{reply}");
    assert_eq!(parts(&mut s), ["plate1"]);
    let face = feature(&mut s, "sketch3")["face"].as_str().unwrap().to_string();
    let circles = |s: &Session| {
        let node = s.graph().find("mirror1").unwrap() as usize;
        let body = s.evaluation().results[node].as_ref().unwrap().body().unwrap();
        datum_ops::unfold(body, &face, 0.44).unwrap().counts()[2]
    };
    let difference = |s: &mut Session| volume(s, "plate1") - volume(s, "mirror1");
    assert_eq!(circles(&s), 2);
    let original_loss = difference(&mut s);
    assert!((original_loss - 36.0 * std::f64::consts::PI).abs() < 1e-7);
    let initial_hash = feature(&mut s, "mirror1")["status"]["hash"].clone();
    run(&mut s, "edit_sketch", json!({"name": "sketch3", "points": {"p1": [-30, -14]}}));
    assert_ne!(feature(&mut s, "mirror1")["status"]["hash"], initial_hash);
    assert_eq!(circles(&s), 2);
    run(&mut s, "edit_sketch", json!({"name": "sketch3", "circles": {"c1": {"center": "p1", "diameter": 8}}}));
    assert_eq!(circles(&s), 2);
    assert!((difference(&mut s) - 64.0 * std::f64::consts::PI).abs() < 1e-7);
}

#[test]
fn a_mirror_of_cuts_can_read_a_planar_face_of_another_body() {
    let mut s = sheet_with_cut();
    run(&mut s, "add", json!({"name": "reference", "op": "prism", "polygon": [[0, 60], [5, 60], [5, 70], [0, 70]], "z0": 0, "z1": 4}));
    let face = run(&mut s, "query_faces", json!({"name": "reference", "normal": [-1, 0, 0]}))["faces"][0]["id"].clone();
    let reply = run(
        &mut s,
        "mirror_cuts",
        json!({
            "name": "mirror1", "body": "extrude1", "sources": ["extrude1"], "support": "reference", "face": face
        }),
    );
    assert_eq!(reply["failed"], json!([]), "{reply}");
    assert_eq!(parts(&mut s), ["plate1", "reference"]);
    assert!((volume(&mut s, "extrude1") - volume(&mut s, "mirror1") - 18.0 * std::f64::consts::PI).abs() < 1e-7);
}

#[test]
fn two_selected_cuts_become_one_feature_in_sheet_history() {
    let mut s = sheet_with_cut();
    let face = feature(&mut s, "sketch3")["face"].clone();
    run(
        &mut s,
        "add",
        json!({"name": "sketch4", "op": "sketch", "inputs": ["extrude1"], "face": face,
            "sketch": {"points": {"p1": [-25, 12]}, "circles": {"c1": {"center": "p1", "diameter": 4}}}}),
    );
    run(&mut s, "add", json!({"name": "extrude2", "op": "extrude", "inputs": ["extrude1", "sketch4"], "mode": "cut", "through": true, "wall": true}));
    let reply = run(
        &mut s,
        "mirror_cuts",
        json!({
            "name": "mirror1", "body": "extrude2", "sources": ["extrude2", "extrude1"], "base": "yz"
        }),
    );
    assert_eq!(reply["failed"], json!([]), "{reply}");
    assert_eq!(parts(&mut s), ["plate1"]);
    assert_eq!(feature(&mut s, "mirror1")["inputs"], json!(["extrude2", "extrude1", "plate1", "sketch3", "extrude2", "extrude1", "sketch4"]));
    let node = s.graph().find("mirror1").unwrap() as usize;
    let body = s.evaluation().results[node].as_ref().unwrap().body().unwrap();
    assert_eq!(datum_ops::unfold(body, face.as_str().unwrap(), 0.44).unwrap().counts()[2], 4);

    let reply = run(
        &mut s,
        "mirror_cuts",
        json!({
            "name": "mirror2", "body": "mirror1", "sources": ["mirror1"], "base": "xz"
        }),
    );
    assert_eq!(reply["failed"], json!([]), "{reply}");
    let node = s.graph().find("mirror2").unwrap() as usize;
    let body = s.evaluation().results[node].as_ref().unwrap().body().unwrap();
    assert_eq!(datum_ops::unfold(body, face.as_str().unwrap(), 0.44).unwrap().counts()[2], 6);
}

#[test]
fn an_original_cut_and_its_mirror_can_be_reflected_together_on_the_other_axis() {
    let mut s = sheet_with_mirror();
    let face = feature(&mut s, "sketch3")["face"].as_str().unwrap().to_string();
    let reply = run(
        &mut s,
        "mirror_cuts",
        json!({
            "name": "mirror2", "body": "mirror1", "sources": ["extrude1", "mirror1"], "base": "xz"
        }),
    );
    assert_eq!(reply["failed"], json!([]), "{reply}");
    assert_eq!(parts(&mut s), ["plate1"]);
    assert_eq!(feature(&mut s, "mirror2")["inputs"], json!(["mirror1", "extrude1", "plate1", "sketch3", "mirror1", "extrude1", "sketch3"]));

    let assert_holes = |s: &Session, x: f64, y: f64, radius: f64| {
        let node = s.graph().find("mirror2").unwrap() as usize;
        let body = s.evaluation().results[node].as_ref().unwrap().body().unwrap();
        let flat = datum_ops::unfold(body, &face, 0.44).unwrap();
        assert_eq!(flat.counts()[2], 4);
        let [o, u, v, _] = flat.frame.unwrap();
        for a in [-x, x] {
            for b in [-y, y] {
                assert!(
                    flat.pieces.iter().any(|piece| {
                        let datum_ops::FlatPiece::Circle { center, radius: actual } = piece else { return false };
                        let world = o + u * center.x + v * center.y;
                        (world.x - a).abs() < 1e-8 && (world.y - b).abs() < 1e-8 && (actual - radius).abs() < 1e-8
                    }),
                    "expected a hole at ({a}, {b}) in {:?}",
                    flat.pieces
                );
            }
        }
    };
    assert_holes(&s, 32.85671191553545, 17.06184012066365, 3.0);
    run(
        &mut s,
        "edit_sketch",
        json!({
            "name": "sketch3", "points": {"p1": [-30, -14]}, "circles": {"c1": {"center": "p1", "diameter": 8}}
        }),
    );
    assert_holes(&s, 30.0, 14.0, 4.0);
}

#[test]
fn circular_sheet_pattern_can_be_created_edited_and_reopened_with_each_axis_support() {
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("circular_sheet_pattern");
    std::fs::create_dir_all(root.join("library/rule")).unwrap();
    std::fs::create_dir_all(root.join("library/material")).unwrap();
    for record in ["rule/Лист 2 мм.json", "material/Сталь 08пс.json"] {
        std::fs::copy(repo.join("library").join(record), root.join("library").join(record)).unwrap();
    }
    std::fs::write(root.join("datum-project.json"), "{}").unwrap();
    let mut s = Session::default();
    let model = repo.join("tests/models/sheet_circular_pattern.json");
    assert_eq!(run(&mut s, "open", json!({"path": model}))["failed"], json!([]));
    let face = top_of(&mut s, "plate1");
    let hole_count = |s: &Session| {
        let pattern = s.value("pattern1").unwrap().body().unwrap();
        let blank = datum_ops::unfold(pattern, &face, 0.44).unwrap();
        blank.counts()[2] - 1 // The circular outline also counts as a circle.
    };
    assert_eq!(hole_count(&s), 4);
    run(&mut s, "remove", json!({"name": "pattern1"}));
    let mut params = json!({"name": "pattern1", "body": "cut1", "sources": ["cut1"], "axis": "axis1", "count": 4, "angle": 360});
    assert_eq!(run(&mut s, "pattern_cuts", params.clone())["failed"], json!([]));
    assert_eq!(hole_count(&s), 4);
    let edge_list = run(&mut s, "query_edges", json!({"name": "pilot"}));
    let edge = edge_list["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|edge| {
            let (a, b) = (&edge["from"]["point"], &edge["to"]["point"]);
            a[0] == 0.0 && a[1] == 0.0 && b[0] == 0.0 && b[1] == 0.0
        })
        .unwrap()["id"]
        .clone();
    let cylinder =
        s.value("plate1").unwrap().body().unwrap().faces().iter().find(|face| matches!(face.surface, datum_brep::Surface::Cylinder(_))).unwrap();
    let cylinder = json!(format!("{:?}", cylinder.id));
    for (axis, edge, face, count, angle) in
        [("axis1", Value::Null, Value::Null, 3, 180), ("pilot", edge, Value::Null, 5, -360), ("plate1", Value::Null, cylinder, 4, 300)]
    {
        params["editing"] = json!(true);
        params["axis"] = json!(axis);
        params["count"] = json!(count);
        params["angle"] = json!(angle);
        for (field, value) in [("edge", &edge), ("face", &face)] {
            if value.is_null() {
                params.as_object_mut().unwrap().remove(field);
            } else {
                params[field] = value.clone();
            }
        }
        assert_eq!(run(&mut s, "pattern_cuts", params.clone())["failed"], json!([]));
        assert_eq!(hole_count(&s), count);
        let hash = s.value("pattern1").unwrap().body().unwrap().hash();
        let path = root.join(format!("{axis}.json"));
        run(&mut s, "save", json!({"path": path}));
        let mut reopened = Session::default();
        assert_eq!(run(&mut reopened, "open", json!({"path": path}))["failed"], json!([]));
        let description = feature(&mut reopened, "pattern1");
        assert_eq!(description["support"], axis);
        assert_eq!(description["sources"], json!(["cut1"]));
        assert_eq!(description["circular"]["edge"], edge);
        assert_eq!(description["circular"]["face"], face);
        assert_eq!(reopened.value("pattern1").unwrap().body().unwrap().hash(), hash);
    }
}
