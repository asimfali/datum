#![allow(clippy::unwrap_used, clippy::panic)] // helpers outside #[test] functions

use datum_model::Session;
use serde_json::{Value, json};

fn run(s: &mut Session, cmd: &str, p: Value) -> Value {
    s.execute(cmd, &p).unwrap_or_else(|e| panic!("{cmd}: {e}"))
}

fn plate(s: &mut Session) {
    run(s, "add", json!({"name": "plate", "op": "prism", "polygon": [[0, 0], [100, 0], [100, 50], [0, 50]], "z0": 0, "z1": 3}));
    run(s, "add", json!({"name": "moved", "op": "transform", "inputs": ["plate"], "translate": [0, 0, 10]}));
}

#[test]
fn edit_is_partial_and_incremental() {
    let mut s = Session::default();
    plate(&mut s);
    let r = run(&mut s, "edit", json!({"name": "moved", "angle_deg": 90}));
    assert_eq!((r["computed"].as_u64(), r["reused"].as_u64()), (Some(1), Some(1)));
    let f = &run(&mut s, "inspect", json!({}))["features"][1];
    assert_eq!((f["angle_deg"].as_f64(), &f["translate"]), (Some(90.0), &json!([0.0, 0.0, 10.0])));
}

#[test]
fn queries() {
    let mut s = Session::default();
    plate(&mut s);
    let m = run(&mut s, "mass_properties", json!({"name": "moved"}));
    assert_eq!(m["volume"].as_f64(), Some(15000.0));
    assert_eq!(m["centroid"], json!([50.0, 25.0, 11.5]));
    let top = run(&mut s, "query_faces", json!({"name": "moved", "normal": [0, 0, 1]}));
    assert_eq!(top["count"].as_u64(), Some(1));
    assert_eq!(top["faces"][0]["offset"].as_f64(), Some(13.0));
    assert_eq!(top["faces"][0]["area"].as_f64(), Some(5000.0));
    // A sketch on the top: (0, 0) over the model's origin, X and Y the model's.
    assert_eq!(top["faces"][0]["sketch_axes"], json!({"origin": [0.0, 0.0, 13.0], "x": [1.0, 0.0, 0.0], "y": [0.0, 1.0, 0.0]}));
    assert_eq!(run(&mut s, "query_faces", json!({"name": "moved"}))["count"].as_u64(), Some(6));
}

#[test]
fn failures_are_reported_not_hidden() {
    let mut s = Session::default();
    plate(&mut s);
    let r = run(&mut s, "edit", json!({"name": "plate", "z1": 0}));
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(2));
    assert!(r["failed"][1]["error"].as_str().unwrap().contains("input `plate` failed"));
    assert!(s.execute("mass_properties", &json!({"name": "moved"})).unwrap_err().contains("failed"));
    assert!(s.execute("remove", &json!({"name": "plate"})).unwrap_err().contains("`moved` uses it"));
    run(&mut s, "remove", json!({"name": "moved"}));
    assert_eq!(s.graph().nodes().len(), 1);
    assert!(s.execute("frobnicate", &json!({})).unwrap_err().contains("unknown command"));
}

#[test]
fn save_and_open_round_trip() {
    let mut s = Session::default();
    plate(&mut s);
    let path = std::env::temp_dir().join(format!("datum-session-{}.json", std::process::id()));
    run(&mut s, "save", json!({"path": path}));
    let mut t = Session::default();
    let r = run(&mut t, "open", json!({"path": path}));
    std::fs::remove_file(&path).ok();
    assert_eq!(r["failed"], json!([]));
    assert_eq!(t.graph(), s.graph());
}

#[test]
fn every_command_has_a_schema() {
    let list = Session::commands();
    let cmds = list["commands"].as_array().unwrap();
    assert!(cmds.iter().all(|c| c["params"]["type"] == "object"));
    let add = cmds.iter().find(|c| c["name"] == "add").unwrap();
    assert!(add["params"].to_string().contains("transform"));
    let variants = add["params"]["allOf"][0]["oneOf"].as_array().unwrap();
    let finish = variants.iter().find(|v| v["properties"]["op"]["const"] == "edge_finish").unwrap();
    for field in ["size", "second", "angle_deg", "base_faces"] {
        assert!(finish["properties"][field].is_object(), "{field}");
    }
}

fn volume(s: &mut Session, name: &str) -> f64 {
    run(s, "mass_properties", json!({"name": name}))["volume"].as_f64().unwrap()
}

/// D57: parameters drive sketch dimensions, extrusion heights and pattern counts; an edit
/// recomputes only the features whose numbers change.
#[test]
fn parameters_drive_the_model() {
    let mut s = Session::default();
    run(&mut s, "set_parameter", json!({"name": "w", "value": 40}));
    run(&mut s, "set_parameter", json!({"name": "t", "value": "w / 8"}));
    run(&mut s, "set_parameter", json!({"name": "n", "value": "2 + 1"}));
    let square = json!({
        "points": {"a": [0, 0], "b": [9, 0], "c": [9, 9], "d": [0, 9]},
        "lines": {"l1": {"from": "a", "to": "b"}, "l2": {"from": "b", "to": "c"}, "l3": {"from": "c", "to": "d"}, "l4": {"from": "d", "to": "a"}},
        "constraints": [
            {"type": "fix", "point": "a"}, {"type": "horizontal", "line": "l1"}, {"type": "vertical", "line": "l2"},
            {"type": "horizontal", "line": "l3"}, {"type": "vertical", "line": "l4"},
            {"type": "length", "line": "l1", "value": "w"}, {"type": "equal", "lines": ["l1", "l2"]}
        ]
    });
    run(&mut s, "add", json!({"name": "base", "op": "sketch", "sketch": square}));
    run(&mut s, "add", json!({"name": "slab", "op": "extrude", "mode": "new", "inputs": ["base"], "z0": 0, "z1": "t"}));
    run(&mut s, "add", json!({"name": "row", "op": "pattern_grid", "inputs": ["slab"], "count": ["n", 1], "step": [["w + 10", 0, 0], [0, 0, 0]]}));
    assert_eq!(volume(&mut s, "row"), 3.0 * 40.0 * 40.0 * 5.0);
    // A thicker slab: the sketch keeps its cache entry, slab and row are recomputed.
    let r = run(&mut s, "set_parameter", json!({"name": "t", "value": 6}));
    assert_eq!((r["computed"].as_u64(), r["reused"].as_u64()), (Some(2), Some(1)));
    assert_eq!(volume(&mut s, "row"), 3.0 * 40.0 * 40.0 * 6.0);
    let p = &run(&mut s, "inspect", json!({}))["parameters"];
    assert_eq!((&p["w"]["value"], &p["t"]["definition"]), (&json!(40.0), &json!(6.0)));

    // Mistakes are named where they bite.
    let failed =
        |r: &Value| r["failed"].as_array().unwrap().iter().map(|f| format!("{}: {}", f["feature"], f["error"])).collect::<Vec<_>>().join("; ");
    let r = run(&mut s, "set_parameter", json!({"name": "n", "value": "2.5"}));
    assert!(failed(&r).contains("a count must be a whole number"), "{}", failed(&r));
    let r = run(&mut s, "set_parameter", json!({"name": "w", "value": "t * size"}));
    assert!(failed(&r).contains("unknown parameter `size`"), "{}", failed(&r));
    let r = run(&mut s, "set_parameter", json!({"name": "w", "value": "t + w"}));
    assert!(failed(&r).contains("depends on itself"), "{}", failed(&r));
    assert!(s.execute("set_parameter", &json!({"name": "2x", "value": 1})).unwrap_err().contains("not a valid parameter name"));

    // Saved and opened again, bit for bit.
    run(&mut s, "set_parameter", json!({"name": "w", "value": 40}));
    run(&mut s, "set_parameter", json!({"name": "n", "value": 3}));
    let path = std::env::temp_dir().join(format!("datum-params-{}.json", std::process::id()));
    run(&mut s, "save", json!({"path": path.display().to_string()}));
    let mut t = Session::default();
    run(&mut t, "open", json!({"path": path.display().to_string()}));
    let _ = std::fs::remove_file(&path);
    assert_eq!(volume(&mut t, "row"), 3.0 * 40.0 * 40.0 * 6.0);
    assert_eq!(datum_model::to_json(t.graph()), datum_model::to_json(s.graph()));
    // A feature removed: the parameters stay (they were lost with it).
    run(&mut s, "remove", json!({"name": "row"}));
    assert_eq!(volume(&mut s, "slab"), 40.0 * 40.0 * 6.0);
    assert_eq!(run(&mut s, "inspect", json!({}))["parameters"]["n"]["value"], json!(3.0));
}

/// The flat blank of the rolled reference sheet goes out as DXF; a sheet body too, a sketch not.
#[test]
fn export_dxf() {
    let mut s = Session::default();
    let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/rolled_perforation.json");
    run(&mut s, "open", json!({"path": model.display().to_string()}));
    let blank =
        &run(&mut s, "inspect", json!({}))["features"].as_array().unwrap().iter().find(|f| f["name"] == "blank").unwrap()["status"]["flat"].clone();
    assert_eq!((blank["lines"].as_u64(), blank["arcs"].as_u64(), blank["circles"].as_u64()), (Some(28), Some(24), Some(100)));
    let path = std::env::temp_dir().join(format!("datum-blank-{}.dxf", std::process::id()));
    let r = run(&mut s, "export_dxf", json!({"name": "blank", "path": path.display().to_string()}));
    assert_eq!(r["pieces"], 152);
    let dxf = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(dxf.matches("\nCIRCLE\n").count(), 100);
    // A sheet body goes out too, laid flat on its own (D164): the uncut sheet's four lines; a sketch is no body.
    let r = run(&mut s, "export_dxf", json!({"name": "sheet", "path": path.display().to_string()}));
    assert_eq!(r["pieces"], 4);
    std::fs::remove_file(&path).unwrap();
    assert!(s.execute("export_dxf", &json!({"name": "profile", "path": path.display().to_string()})).unwrap_err().contains("no body"));
}

/// The middle of an outline replaced by another section (a library element in place of a piece
/// of the chain): what stands on the faces of the sections kept, and on the caps, stays; what
/// stood on a removed section's face is reported lost, not moved onto a new one.
#[test]
fn a_replaced_section_loses_only_its_own_faces() {
    let mut s = Session::default();
    run(
        &mut s,
        "add",
        json!({"name": "profile", "op": "sketch", "sketch": {
            "points": {"p1": [0, 0], "p2": [20, 60], "p3": [60, 80], "p4": [120, 50], "p5": [130, 0]},
            "lines": {"l1": {"from": "p1", "to": "p2"}, "l2": {"from": "p2", "to": "p3"}, "l3": {"from": "p3", "to": "p4"},
                      "l4": {"from": "p4", "to": "p5"}, "base": {"from": "p5", "to": "p1"}},
            "constraints": [{"type": "fix", "point": "p1"}, {"type": "length", "line": "l1", "value": 60}]
        }}),
    );
    run(&mut s, "add", json!({"name": "body", "op": "extrude", "mode": "new", "inputs": ["profile"], "z0": 0, "z1": 10}));
    let face = |s: &mut Session, normal: [f64; 3]| {
        let r = run(s, "query_faces", json!({"name": "body", "normal": normal}));
        assert_eq!(r["count"].as_u64(), Some(1), "{r}");
        r["faces"][0]["id"].clone()
    };
    for (name, normal) in [("on_l1", [-3.0, 1.0, 0.0]), ("on_l3", [1.0, 2.0, 0.0]), ("on_top", [0.0, 0.0, 1.0])] {
        let id = face(&mut s, normal);
        run(&mut s, "add", json!({"name": name, "op": "sketch", "inputs": ["body"], "face": id, "sketch": {"points": {"q": [0, 0]}}}));
    }
    let r = run(
        &mut s,
        "edit_sketch",
        json!({"name": "profile",
        "points": {"p3": null, "p6": [50, 20], "p7": [80, 70]},
        "lines": {"l5": {"from": "p2", "to": "p6"}, "l6": {"from": "p6", "to": "p7"}, "l7": {"from": "p7", "to": "p4"}}}),
    );
    let failed = |r: &Value| -> Vec<String> {
        assert!(r["failed"].as_array().unwrap().iter().all(|f| f["error"].as_str().unwrap().contains("lost reference")), "{r}");
        r["failed"].as_array().unwrap().iter().map(|f| f["feature"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!(failed(&r), ["on_l3"]);
    let kept = &run(&mut s, "inspect", json!({}))["features"][0]["sketch"];
    assert!(kept["constraints"].as_array().unwrap().contains(&json!({"type": "length", "line": "l1", "value": 60.0})), "{kept}");
    // The corner the outline starts at replaced too: the caps are the feature's, not that point's.
    let r = run(
        &mut s,
        "edit_sketch",
        json!({"name": "profile",
        "points": {"p1": null, "p8": [0, 10], "p9": [10, 0]},
        "lines": {"l8": {"from": "p9", "to": "p8"}, "l9": {"from": "p8", "to": "p2"}, "l10": {"from": "p5", "to": "p9"}},
        "add_constraints": [{"type": "fix", "point": "p9"}]}),
    );
    assert_eq!(failed(&r), ["on_l1", "on_l3"]);
}

/// The user's chain with its middle cut out: a section from the library put between the two
/// ends left, turned toward the second, coincident with both; one of its lines keeps the name
/// of the line it replaces.
#[test]
fn an_element_between_two_points_of_a_chain() {
    let mut s = Session::default();
    run(
        &mut s,
        "add",
        json!({"name": "path", "op": "sketch", "sketch": {
            "points": {"p1": [0, 0], "p2": [20, 60], "p4": [120, 50], "p5": [130, 0]},
            "lines": {"l1": {"from": "p1", "to": "p2"}, "l4": {"from": "p4", "to": "p5"}},
            "constraints": [{"type": "fix", "point": "p1"}, {"type": "fix", "point": "p2"}, {"type": "fix", "point": "p4"}, {"type": "fix", "point": "p5"}]
        }}),
    );
    // A notch: in, across, out; the width across a parameter.
    let notch = json!({"name": "Notch", "anchors": ["s", "e"], "fit": "align",
        "parameters": [{"name": "width", "value": 15}],
        "sketch": {"points": {"s": [0, 0], "a": [3, -1], "b": [7, -1], "e": [10, 0]},
                   "lines": {"in": {"from": "s", "to": "a"}, "bottom": {"from": "a", "to": "b"}, "out": {"from": "b", "to": "e"}},
                   "constraints": [{"type": "equal", "lines": ["in", "out"]}, {"type": "distance", "points": ["a", "b"], "value": "width"}]}});
    let r = run(&mut s, "insert_element", json!({"name": "path", "element": notch, "at": ["p2", "p4"], "names": {"bottom": "l3"}}));
    assert!(r["failed"].as_array().unwrap().is_empty(), "{r}");
    assert_eq!(r["names"]["bottom"], "l3", "{r}");
    let sketch = &run(&mut s, "inspect", json!({}))["features"][0]["sketch"];
    let c = sketch["constraints"].as_array().unwrap();
    let start = r["names"]["s"].as_str().unwrap();
    assert!(c.contains(&json!({"type": "coincident", "points": [start, "p2"]})), "{sketch}");
    assert!(c.contains(&json!({"type": "distance", "points": [r["names"]["a"], r["names"]["b"]], "value": 15.0})), "{sketch}");
    assert!(sketch["points"].get("s").is_none(), "new names, not the element's");
    assert!(sketch.get("groups").is_none_or(|g| g.as_object().unwrap().is_empty()), "no preset, no group: {sketch}");
    let notch = json!({"name": "Notch", "parameters": [{"name": "width", "value": 15}], "presets": {"Deep": {"width": 20}}, "anchors": ["s"], "sketch": {"points": {"s": [0, 0], "t": [1, 0]}, "lines": {"in": {"from": "s", "to": "t"}}}});
    let r = run(&mut s, "insert_element", json!({"name": "path", "element": notch, "preset": "Deep", "at": ["p2"]}));
    let sketch = &run(&mut s, "inspect", json!({}))["features"][0]["sketch"];
    assert_eq!(sketch["groups"]["Deep"], json!([r["names"]["s"], r["names"]["t"], r["names"]["in"]]), "{sketch}");
    // Unknown elements and spots are refused, the model left as it was.
    assert!(s.execute("insert_element", &json!({"name": "path", "element": "Nothing", "at": ["p2"]})).unwrap_err().contains("no element"));
    assert!(s.execute("insert_element", &json!({"name": "path", "element": "Rectangle", "at": ["q"]})).unwrap_err().contains("no point `q`"));
}

/// An element inserted with `mirror` is placed reflected left-right about its first anchor:
/// only the mirrored copy goes in, with as many names as the element has (D258).
#[test]
fn an_element_inserted_mirrored() {
    let mut s = Session::default();
    run(&mut s, "add", json!({"name": "s", "op": "sketch", "sketch": {"points": {"o": [0, 0]}}}));
    let hook = json!({"name": "Hook", "anchors": ["a"],
        "sketch": {"points": {"a": [0, 0], "b": [2, 0]}, "lines": {"l": {"from": "a", "to": "b"}}}});
    // Without the flag, the element is placed as it is: b to the right of the spot.
    let plain = run(&mut s, "insert_element", json!({"name": "s", "element": hook, "at": [[10, 0]]}));
    assert!(plain["failed"].as_array().unwrap().is_empty(), "{plain}");
    let sketch = &run(&mut s, "inspect", json!({}))["features"][0]["sketch"];
    let b = plain["names"]["b"].as_str().unwrap();
    assert_eq!(sketch["points"][b], json!([12.0, 0.0]), "{sketch}");
    // Mirrored: b to the left of the spot, and only one copy of the element.
    let r = run(&mut s, "insert_element", json!({"name": "s", "element": hook, "at": [[20, 0]], "mirror": true}));
    assert!(r["failed"].as_array().unwrap().is_empty(), "{r}");
    assert_eq!(r["names"].as_object().unwrap().len(), 3, "two points and a line, once: {r}");
    let sketch = &run(&mut s, "inspect", json!({}))["features"][0]["sketch"];
    let b = r["names"]["b"].as_str().unwrap();
    assert_eq!(sketch["points"][b], json!([18.0, 0.0]), "{sketch}");
    assert_eq!(sketch["points"].as_object().unwrap().len(), 5, "the origin and two copies, not three: {sketch}");
    assert_eq!(sketch["lines"].as_object().unwrap().len(), 2, "{sketch}");
}

/// A project's library comes over the built-in one: an element of the same name replaces it.
#[test]
fn the_project_library_comes_first() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("library_project");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("library/sketch")).unwrap();
    std::fs::create_dir_all(root.join("part")).unwrap();
    std::fs::write(root.join("datum-project.json"), "{}").unwrap();
    let own = json!({"name": "Rectangle", "description": "ours", "anchors": ["a"], "sketch": {"points": {"a": [0, 0]}}});
    std::fs::write(root.join("library/sketch/rect.json"), own.to_string()).unwrap();
    std::fs::write(root.join("library/sketch/broken.json"), "{\"name\": \"x\"}").unwrap();
    // Two of a name in one folder: both kept, not one over the other.
    let twin = json!({"name": "New element", "anchors": ["a"], "sketch": {"points": {"a": [0, 0]}}});
    std::fs::write(root.join("library/sketch/test.json"), twin.to_string()).unwrap();
    std::fs::write(root.join("library/sketch/test2.json"), twin.to_string()).unwrap();
    let mut s = Session::default();
    let lib = run(&mut s, "library", json!({}));
    assert_eq!(lib["elements"][0]["source"], "built_in", "no project without a model file: {lib}");
    run(&mut s, "save", json!({"path": root.join("part/plate.json")}));
    let lib = run(&mut s, "library", json!({}));
    assert_eq!((&lib["elements"][0]["source"], &lib["elements"][0]["description"]), (&json!("project"), &json!("ours")), "{lib}");
    assert!(lib["skipped"][0].as_str().unwrap().contains("broken.json"), "{lib}");
    assert_eq!(lib["elements"].as_array().unwrap().iter().filter(|e| e["name"] == "New element").count(), 2, "{lib}");
    let model = root.join("part/plate.json");
    assert_eq!(datum_model::workspace::root(Some(&model)), Some(root.clone()), "the project holds part, assembly, drawing, library");
    assert_eq!(datum_model::library::folder("sketch", Some(&model)), Ok(root.join("library/sketch")));
    // The project names its library otherwise (D141): read from there, the old folder said.
    std::fs::write(root.join("datum-project.json"), r#"{"folders": {"library": "Библиотека"}}"#).unwrap();
    std::fs::create_dir_all(root.join("Библиотека/sketch")).unwrap();
    let mut renamed = own.clone();
    renamed["description"] = json!("renamed");
    std::fs::write(root.join("Библиотека/sketch/rect.json"), renamed.to_string()).unwrap();
    let lib = run(&mut s, "library", json!({}));
    assert_eq!(lib["elements"][0]["description"], "renamed", "{lib}");
    assert!(lib["skipped"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("the project keeps its library in")), "{lib}");
    assert_eq!(datum_model::library::folder("sketch", Some(&model)), Ok(root.join("Библиотека/sketch")));
}

/// The subfolders of `library/<level>` group elements (D259): one name in two groups is two
/// elements; `library` tells each one's group, and `put_library`, `remove_library`, `to_library`
/// and `insert_element` address one by it.
#[test]
fn the_library_folders_are_groups() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("library_groups");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("part")).unwrap();
    std::fs::write(root.join("datum-project.json"), "{}").unwrap();
    let mut s = Session::default();
    run(&mut s, "save", json!({"path": root.join("part/plate.json")}));
    let plate = json!({"name": "Плита", "anchors": ["a"], "sketch": {"points": {"a": [0, 0]}}});
    let put = |s: &mut Session, group: &str| s.execute("put_library", &json!({"level": "sketch", "element": plate, "group": group}));
    let saved = put(&mut s, "Плиты/Перегородки").unwrap();
    let saved_path = root.join("library").join("sketch").join("Плиты").join("Перегородки").join("Плита.json");
    assert_eq!(saved["saved"], json!(saved_path.display().to_string()));
    put(&mut s, "Косынки").unwrap();
    // One name in two groups: both listed, each with its group; the top has none.
    run(&mut s, "put_library", json!({"level": "sketch", "element": {"name": "Верхний", "anchors": ["a"], "sketch": {"points": {"a": [0, 0]}}}}));
    let lib = run(&mut s, "library", json!({}));
    let of =
        |name: &str| -> Vec<Value> { lib["elements"].as_array().unwrap().iter().filter(|e| e["name"] == name).map(|e| e["group"].clone()).collect() };
    assert_eq!(of("Плита"), [json!("Косынки"), json!("Плиты/Перегородки")], "{lib}");
    assert_eq!(of("Верхний"), [Value::Null], "no group at the top: {lib}");
    // A name in two groups is removed by its group; without one the groups are listed.
    let why = s.execute("remove_library", &json!({"level": "sketch", "name": "Плита"})).unwrap_err();
    assert!(why.contains("Косынки") && why.contains("Плиты/Перегородки") && why.contains("name the group"), "{why}");
    // Inserted by its group: the element of that group, not the other.
    run(
        &mut s,
        "add",
        json!({"name": "s", "op": "sketch", "sketch": {
        "points": {"p1": [0, 0], "p2": [10, 0]},
        "lines": {"l1": {"from": "p1", "to": "p2"}},
        "constraints": [{"type": "fix", "point": "p1"}, {"type": "fix", "point": "p2"}]}}),
    );
    let r = run(&mut s, "insert_element", json!({"name": "s", "element": "Плита", "group": "Косынки", "at": [[5, 5]]}));
    assert!(r["failed"].as_array().unwrap().is_empty(), "{r}");
    let wrong = s.execute("insert_element", &json!({"name": "s", "element": "Плита", "group": "Нет", "at": [[0, 0]]})).unwrap_err();
    assert!(wrong.contains("in group `Нет`"), "{wrong}");
    // A name in two groups without a group: the groups are listed, nothing is taken silently.
    let why = s.execute("insert_element", &json!({"name": "s", "element": "Плита", "at": [[0, 0]]})).unwrap_err();
    assert!(why.contains("Косынки") && why.contains("Плиты/Перегородки") && why.contains("name the group"), "{why}");
    let gone = run(&mut s, "remove_library", json!({"level": "sketch", "name": "Плита", "group": "Косынки"}));
    assert_eq!(gone["removed"], json!(root.join("library").join("sketch").join("Косынки").join("Плита.json").display().to_string()));
    let lib = run(&mut s, "library", json!({}));
    assert_eq!(lib["elements"].as_array().unwrap().iter().filter(|e| e["name"] == "Плита").count(), 1, "{lib}");
    // The one left is found by its name alone, and kept into a group by `to_library`.
    let r = run(&mut s, "insert_element", json!({"name": "s", "element": "Плита", "at": [[20, 5]]}));
    assert!(r["failed"].as_array().unwrap().is_empty(), "{r}");
    let kept = run(&mut s, "to_library", json!({"name": "s", "select": ["l1"], "element": "Отрезок", "group": "Группы/Отрезки"}));
    assert_eq!(kept["saved"], json!(root.join("library").join("sketch").join("Группы").join("Отрезки").join("Отрезок.json").display().to_string()));
    let lib = run(&mut s, "library", json!({}));
    let kept = lib["elements"].as_array().unwrap().iter().find(|e| e["name"] == "Отрезок").unwrap();
    assert_eq!(kept["group"], "Группы/Отрезки", "{lib}");
}

/// Materials are the enterprise's own (D178): none built in; written, renamed and removed as
/// files of the project's library, as the table editor and an agent do it.
#[test]
fn materials_are_written_renamed_and_removed() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("library_material");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("part")).unwrap();
    std::fs::write(root.join("datum-project.json"), "{}").unwrap();
    let mut s = Session::default();
    run(&mut s, "save", json!({"path": root.join("part/plate.json")}));
    let names = |s: &mut Session| -> Vec<Value> {
        run(s, "library", json!({"level": "material"}))["elements"].as_array().unwrap().iter().map(|e| e["name"].clone()).collect()
    };
    assert!(names(&mut s).is_empty(), "none built in");
    let steel = json!({"name": "08пс", "designation": "Лист [Б-ПН-{t} ГОСТ 19903-2015 | 08пс ГОСТ 16523-97]", "density": 7850});
    let r = run(&mut s, "put_library", json!({"level": "material", "element": steel}));
    assert_eq!(std::path::PathBuf::from(r["saved"].as_str().unwrap()), root.join("library/material/08пс.json"));
    let lib = run(&mut s, "library", json!({"level": "material"}));
    assert_eq!((&lib["elements"][0]["source"], &lib["elements"][0]["density"]), (&json!("project"), &json!(7850)), "{lib}");
    let put = |s: &mut Session, element: Value, was: &str| s.execute("put_library", &json!({"level": "material", "element": element, "was": was}));
    assert!(put(&mut s, json!({"name": "x", "density": 0}), "x").unwrap_err().contains("density"));
    assert!(put(&mut s, json!({"name": "x", "grade": "08пс"}), "x").unwrap_err().contains("has no `grade`"));
    put(&mut s, json!({"name": "Ст3"}), "Ст3").unwrap();
    assert!(put(&mut s, json!({"name": "Ст3"}), "08пс").unwrap_err().contains("already"), "a rename onto another");
    let mut renamed = steel.clone();
    renamed["name"] = json!("08пс лист");
    put(&mut s, renamed, "08пс").unwrap();
    assert_eq!(names(&mut s), [json!("08пс лист"), json!("Ст3")], "the old file gone");
    assert!(!root.join("library/material/08пс.json").exists());
    run(&mut s, "remove_library", json!({"level": "material", "name": "Ст3"}));
    assert_eq!(names(&mut s), [json!("08пс лист")]);
    assert!(s.execute("remove_library", &json!({"level": "sketch", "name": "Rectangle"})).unwrap_err().contains("built in"));
}

/// A rule is of a material (D179): one of no material in the library is refused; a material
/// renamed takes its rules along, one with rules is not removed; a sheet rule's bend radius may
/// be a formula of the thickness, so may its corner gap and relief's Ø; a part's rule has none.
#[test]
fn rules_are_of_a_material() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("library_rule");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("part")).unwrap();
    std::fs::write(root.join("datum-project.json"), "{}").unwrap();
    let mut s = Session::default();
    run(&mut s, "save", json!({"path": root.join("part/plate.json")}));
    let put = |s: &mut Session, level: &str, element: Value| s.execute("put_library", &json!({"level": level, "element": element}));
    let sheet = json!({"name": "08пс 2", "kind": "sheet", "material": "08пс", "thickness": 2, "radius": "1.5 * t"});
    assert!(put(&mut s, "rule", sheet.clone()).unwrap_err().contains("no material `08пс`"));
    put(&mut s, "material", json!({"name": "08пс"})).unwrap();
    put(&mut s, "rule", sheet).unwrap();
    put(&mut s, "rule", json!({"name": "08пс 3", "kind": "sheet", "material": "08пс", "thickness": 3, "radius": "t", "k_factor": 0.4, "corner_gap": 0, "relief_diameter": "2 * t"})).unwrap();
    put(&mut s, "rule", json!({"name": "08пс", "kind": "part", "material": "08пс"})).unwrap();
    for (rule, why) in [
        (json!({"name": "x", "kind": "sheet"}), "needs the `material`"),
        (json!({"name": "x", "kind": "plate", "material": "08пс"}), "`kind`"),
        (json!({"name": "x", "kind": "part", "material": "08пс", "thickness": 2}), "has no `thickness`"),
        (json!({"name": "x", "kind": "sheet", "material": "08пс", "thickness": 2, "radius": "2 * s"}), "`radius`"),
        (json!({"name": "x", "kind": "sheet", "material": "08пс", "thickness": 0}), "`thickness`"),
        (json!({"name": "x", "kind": "part", "material": "08пс", "corner_gap": 1}), "has no `corner_gap`"),
        (json!({"name": "x", "kind": "sheet", "material": "08пс", "thickness": 2, "radius": "t", "corner_gap": "-t"}), "`corner_gap`"),
        (json!({"name": "x", "kind": "sheet", "material": "08пс", "thickness": 2, "radius": "t", "relief_diameter": 0}), "`relief_diameter`"),
    ] {
        assert!(put(&mut s, "rule", rule.clone()).unwrap_err().contains(why), "{rule}");
    }
    let r = s.execute("remove_library", &json!({"level": "material", "name": "08пс"})).unwrap_err();
    assert!(r.contains("`08пс 2`") && r.contains("`08пс`"), "{r}");
    run(&mut s, "put_library", json!({"level": "material", "element": {"name": "08пс ГОСТ"}, "was": "08пс"}));
    let rules = run(&mut s, "library", json!({"level": "rule"}));
    let of: Vec<&Value> = rules["elements"].as_array().unwrap().iter().map(|r| &r["material"]).collect();
    assert_eq!(of, [&json!("08пс ГОСТ"); 3], "{rules}");
    assert_eq!(datum_model::library::of_thickness(&json!("1.5 * t"), 2.0), Ok(3.0));
}

/// A piece of sketch kept in the project's library and placed again: the model's parameters its
/// dimensions name become the element's, in the order asked; placed, it is sized by the answers.
#[test]
fn a_selection_kept_in_the_library_and_placed_again() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("library_keep");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("part")).unwrap();
    std::fs::write(root.join("datum-project.json"), "{}").unwrap();
    let mut s = Session::default();
    run(&mut s, "set_parameter", json!({"name": "w", "value": 80}));
    run(&mut s, "set_parameter", json!({"name": "h", "value": 30}));
    run(
        &mut s,
        "add",
        json!({"name": "outline", "op": "sketch", "sketch": {
            "points": {"a": [0, 0], "b": [80, 0], "c": [80, 30], "d": [0, 30]},
            "lines": {"bottom": {"from": "a", "to": "b"}, "right": {"from": "b", "to": "c"}, "top": {"from": "c", "to": "d"}, "left": {"from": "d", "to": "a"}},
            "constraints": [{"type": "fix", "point": "origin"}, {"type": "coincident", "points": ["a", "origin"]},
                            {"type": "horizontal", "line": "bottom"}, {"type": "vertical", "line": "right"}, {"type": "horizontal", "line": "top"}, {"type": "vertical", "line": "left"},
                            {"type": "length", "line": "bottom", "value": "w"}, {"type": "length", "line": "left", "value": "h / 2 + 15"}]
        }}),
    );
    run(&mut s, "save", json!({"path": root.join("part/plate.json")}));
    let r = run(
        &mut s,
        "to_library",
        json!({"name": "outline", "select": ["bottom", "right", "top", "left"], "element": "Plate: w × h",
        "description": "a plate", "order": ["h"], "anchors": ["a", "c"]}),
    );
    assert_eq!((&r["element"]["anchors"], &r["element"]["fit"]), (&json!(["a", "c"]), &Value::Null), "the engineer's points: {r}");
    let saved = std::path::PathBuf::from(r["saved"].as_str().unwrap());
    assert_eq!(saved, root.join("library/sketch/Plate_ w × h.json"), "in the project's library, a name a file system takes");
    let e = &r["element"];
    assert_eq!(e["parameters"], json!([{"name": "h", "value": 30.0}, {"name": "w", "value": 80.0}]), "asked in the order given: {e}");
    let c = e["sketch"]["constraints"].as_array().unwrap();
    assert!(!c.iter().any(|c| c.to_string().contains("origin")), "what ties to the origin stays behind: {e}");
    assert!(s.execute("to_library", &json!({"name": "outline", "select": ["bottom"], "element": "Plate: w × h"})).unwrap_err().contains("exists"));
    let ask = |dim: &str| json!({"name": "outline", "select": ["bottom", "left"], "element": "Corner", "ask": {dim: "x"}});
    assert!(s.execute("to_library", &ask("length bottom")).unwrap_err().contains("is not a number"), "given by `w` already");
    assert!(s.execute("to_library", &ask("vertical right")).unwrap_err().contains("no dimension"), "a constraint without a value");
    let refused = s.execute("to_library", &json!({"name": "outline", "select": ["bottom"], "element": "x", "anchors": ["c"]})).unwrap_err();
    assert!(refused.contains("anchor `c` is not a point"), "an insertion point outside the piece: {refused}");
    let lib = run(&mut s, "library", json!({}));
    assert!(lib["elements"].as_array().unwrap().iter().any(|e| e["name"] == "Plate: w × h" && e["source"] == "project"), "{lib}");
    run(&mut s, "add", json!({"name": "other", "op": "sketch", "sketch": {"points": {}}}));
    let r = run(&mut s, "insert_element", json!({"name": "other", "element": "Plate: w × h", "at": [[100, 0]], "values": {"h": 10}}));
    assert!(r["failed"].as_array().unwrap().is_empty(), "{r}");
    let other = &run(&mut s, "inspect", json!({}))["features"][1]["sketch"];
    let lengths: Vec<&Value> = other["constraints"].as_array().unwrap().iter().filter(|c| c["type"] == "length").map(|c| &c["value"]).collect();
    assert_eq!(lengths, [&json!(80.0), &json!(20.0)], "w as kept, h answered 10: {other}");
}

/// A constraint reaching out of the piece kept (l5 ⊥ l4, l4 left behind) becomes a socket: put
/// again, it is completed by a line of the sketch, or left open and said so.
#[test]
fn a_constraint_reaching_out_is_a_socket() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("library_links");
    let _ = std::fs::remove_dir_all(&root);
    let mut s = Session::default();
    run(
        &mut s,
        "add",
        json!({"name": "path", "op": "sketch", "sketch": {
            "points": {"p4": [0, 0], "p5": [10, 2], "p6": [11, -3], "p7": [16, -2]},
            "lines": {"l4": {"from": "p4", "to": "p5"}, "l5": {"from": "p5", "to": "p6"}, "l6": {"from": "p6", "to": "p7"}},
            "constraints": [{"type": "perpendicular", "lines": ["l4", "l5"]}, {"type": "perpendicular", "lines": ["l5", "l6"]},
                            {"type": "length", "line": "l5", "value": 5}]
        }}),
    );
    let r = run(
        &mut s,
        "to_library",
        json!({"name": "path", "select": ["l5", "l6"], "element": "Step", "anchors": ["p5"], "path": root.join("step.json")}),
    );
    assert_eq!(r["element"]["links"], json!([{"constraint": {"type": "perpendicular", "lines": ["?", "l5"]}, "kind": "line"}]), "{r}");
    let step = r["element"].clone();
    // Put at the end of l6, its socket given l6: the new l5 is perpendicular to it.
    let r = run(&mut s, "insert_element", json!({"name": "path", "element": step, "at": ["p7"], "links": {"perpendicular ? l5": "l6"}}));
    assert!(r["failed"].as_array().unwrap().is_empty() && r["open_links"] == json!([]), "{r}");
    let new_l5 = r["names"]["l5"].as_str().unwrap();
    let c = &run(&mut s, "inspect", json!({}))["features"][0]["sketch"]["constraints"];
    assert!(c.as_array().unwrap().contains(&json!({"type": "perpendicular", "lines": ["l6", new_l5]})), "{c}");
    // Not given: open, and said so; given a point: refused.
    let r = run(&mut s, "insert_element", json!({"name": "path", "element": step, "at": [[40, 0]]}));
    assert_eq!(r["open_links"].as_array().unwrap().len(), 1, "{r}");
    let refused =
        s.execute("insert_element", &json!({"name": "path", "element": step, "at": [[60, 0]], "links": {"perpendicular ? l5": "p4"}})).unwrap_err();
    assert!(refused.contains("takes a line"), "{refused}");
}

/// A line and its dimension picked together and deleted: the dimension is removed by name, and
/// the line's removal does not look for it again (a frame picks both).
#[test]
fn a_line_deleted_with_its_dimension() {
    let mut s = Session::default();
    run(
        &mut s,
        "add",
        json!({"name": "s", "op": "sketch", "sketch": {
            "points": {"p9": [0, 0], "p10": [5, 0]}, "lines": {"l8": {"from": "p9", "to": "p10"}},
            "constraints": [{"type": "horizontal", "line": "l8"}, {"type": "length", "line": "l8", "value": 5.0}]
        }}),
    );
    let r =
        run(&mut s, "edit_sketch", json!({"name": "s", "lines": {"l8": null}, "remove_constraints": [{"type": "length", "line": "l8", "value": 5}]}));
    assert_eq!(r["also_removed"], json!(["constraints: 1"]), "the horizontal went with the line: {r}");
    assert!(
        s.execute("edit_sketch", &json!({"name": "s", "remove_constraints": [{"type": "length", "line": "l8", "value": 5}]}))
            .unwrap_err()
            .contains("no constraint")
    );
}

/// `inspect` says whether the model differs from its file: after an edit it does, after a save
/// or an undo back to what was saved it does not.
#[test]
fn modified_since_saved() {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("modified.json");
    let mut s = Session::default();
    let modified = |s: &mut Session| run(s, "inspect", json!({}))["modified"].as_bool().unwrap();
    assert!(!modified(&mut s), "an empty new model");
    plate(&mut s);
    assert!(modified(&mut s));
    run(&mut s, "save", json!({"path": path}));
    assert!(!modified(&mut s));
    run(&mut s, "edit", json!({"name": "moved", "angle_deg": 30}));
    assert!(modified(&mut s));
    run(&mut s, "undo", json!({}));
    assert!(!modified(&mut s), "back to what was saved");
    run(&mut s, "open", json!({"path": path}));
    assert!(!modified(&mut s));
}

fn title_of(s: &mut Session, name: &str) -> Value {
    run(s, "inspect", json!({}))["features"].as_array().unwrap().iter().find(|f| f["name"] == name).unwrap()["title"].clone()
}

#[test]
fn a_title_is_shown_saved_and_undone() {
    let mut s = Session::default();
    plate(&mut s);
    assert_eq!(title_of(&mut s, "plate"), Value::Null);
    run(&mut s, "set_title", json!({"name": "plate", "title": "Основание"}));
    assert_eq!(title_of(&mut s, "plate"), json!("Основание"));
    assert_eq!(title_of(&mut s, "moved"), Value::Null);
    let path = std::env::temp_dir().join(format!("datum-title-{}.json", std::process::id()));
    run(&mut s, "save", json!({"path": path}));
    let mut t = Session::default();
    run(&mut t, "open", json!({"path": path}));
    std::fs::remove_file(&path).ok();
    assert_eq!(title_of(&mut t, "plate"), json!("Основание"));
    assert_eq!(t.graph(), s.graph());
    run(&mut s, "set_title", json!({"name": "plate", "title": ""}));
    assert_eq!(title_of(&mut s, "plate"), Value::Null);
    run(&mut s, "undo", json!({}));
    assert_eq!(title_of(&mut s, "plate"), json!("Основание"));
    run(&mut s, "set_title", json!({"name": "plate", "title": null}));
    assert_eq!(title_of(&mut s, "plate"), Value::Null);
    run(&mut s, "undo", json!({}));
    run(&mut s, "undo", json!({}));
    assert_eq!(title_of(&mut s, "plate"), Value::Null);
    run(&mut s, "redo", json!({}));
    assert_eq!(title_of(&mut s, "plate"), json!("Основание"));
}

#[test]
fn titles_are_unique_and_not_keys() {
    let mut s = Session::default();
    plate(&mut s);
    run(&mut s, "set_title", json!({"name": "plate", "title": "Основание"}));
    let e = s.execute("set_title", &json!({"name": "moved", "title": " Основание "})).unwrap_err();
    assert!(e.contains("`moved`") && e.contains("`plate`"), "{e}");
    let e = s.execute("set_title", &json!({"name": "moved", "title": "plate"})).unwrap_err();
    assert!(e.contains("key") && e.contains("`plate`"), "{e}");
    let e = s.execute("add", &json!({"name": "Основание", "op": "transform", "inputs": ["plate"], "translate": [0, 0, 1]})).unwrap_err();
    assert!(e.contains("title of feature `plate`"), "{e}");
    let e =
        s.execute("add", &json!({"name": "third", "title": "moved", "op": "transform", "inputs": ["plate"], "translate": [0, 0, 1]})).unwrap_err();
    assert!(e.contains("`third`") && e.contains("`moved`"), "{e}");
    assert_eq!(s.graph().nodes().len(), 2);
    let file = r#"{"format": "datum/1", "features": [
        {"name": "a", "title": "Бобышка", "op": "prism", "polygon": [[0, 0], [1, 0], [1, 1]], "z0": 0, "z1": 1},
        {"name": "b", "title": "Бобышка", "op": "prism", "polygon": [[0, 0], [1, 0], [1, 1]], "z0": 0, "z1": 1}]}"#;
    let e = datum_model::parse(file).unwrap_err().to_string();
    assert!(e.contains("`b`") && e.contains("`a`"), "{e}");
}

#[test]
fn a_title_is_no_name_for_commands() {
    let mut s = Session::default();
    plate(&mut s);
    run(&mut s, "set_title", json!({"name": "plate", "title": "Карман"}));
    let e = s.execute("mass_properties", &json!({"name": "Карман"})).unwrap_err();
    assert!(e.contains("it is the title of feature `plate`") && e.contains("take the key"), "{e}");
    let e = s.execute("edit", &json!({"name": "Карман", "z1": 4})).unwrap_err();
    assert!(e.contains("`plate`"), "{e}");
    assert_eq!(s.execute("mass_properties", &json!({"name": "nothing"})).unwrap_err(), "no feature named `nothing`");
}

/// A project folder under the test directory, empty and marked with `datum-project.json`.
fn project_folder(name: &str) -> std::path::PathBuf {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("part")).unwrap();
    std::fs::write(root.join("datum-project.json"), "{}").unwrap();
    root
}

fn put_rule(s: &mut Session, material: &str, rule: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let m = run(s, "put_library", json!({"level": "material", "element": {"name": material, "density": 7850}}));
    let r = run(
        s,
        "put_library",
        json!({"level": "rule", "element": {"name": rule, "kind": "sheet", "material": material, "thickness": 2, "radius": "t"}}),
    );
    (m["saved"].as_str().unwrap().into(), r["saved"].as_str().unwrap().into())
}

/// Builds a plate by `rule` from a rectangle; the error of the build, if any.
fn build_plate(s: &mut Session, rule: &str) -> Result<Value, String> {
    let points = json!({"a": [0, 0], "b": [100, 0], "c": [100, 50], "d": [0, 50]});
    let line = |a: &str, b: &str| json!({"from": a, "to": b});
    s.execute(
        "add",
        &json!({"name": "skel", "op": "sketch", "sketch": {"points": points,
        "lines": {"ab": line("a", "b"), "bc": line("b", "c"), "cd": line("c", "d"), "da": line("d", "a")}}}),
    )?;
    s.execute("plate", &json!({"name": "face", "sketch": "skel", "rule": rule}))?;
    let inspect = s.execute("inspect", &json!({}))?;
    Ok(inspect)
}

fn has_feature(inspect: &Value, name: &str) -> bool {
    inspect.to_string().contains(&format!("\"{name}\""))
}

/// An unsaved model works in the project it was created in (`new` with `project`): the library
/// is written there, not beside the program, and its rules are seen before the first save.
#[test]
fn an_unsaved_model_works_in_its_project() {
    let root = project_folder("session_project_new");
    let mut s = Session::default();
    run(&mut s, "new", json!({"project": root.display().to_string()}));
    let (m, r) = put_rule(&mut s, "ProjMat", "ProjRule");
    assert_eq!(m, root.join("library/material/ProjMat.json"));
    assert_eq!(r, root.join("library/rule/ProjRule.json"));
    assert!(m.is_file() && r.is_file());
    let program = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
    assert!(!program.join("library/material/ProjMat.json").exists() && !program.join("library/rule/ProjRule.json").exists());
    let built = build_plate(&mut s, "ProjRule").unwrap_or_else(|e| panic!("plate by a project rule before the first save: {e}"));
    assert!(has_feature(&built, "face"), "{built}");
    let _ = std::fs::remove_dir_all(&root);
}

/// `set_project` on an unsaved model brings its rules; with none they are gone again.
#[test]
fn set_project_changes_what_an_unsaved_model_sees() {
    let root = project_folder("session_project_set");
    let mut writer = Session::default();
    run(&mut writer, "new", json!({"project": root.display().to_string()}));
    put_rule(&mut writer, "SetMat", "SetRule");
    let rules = |s: &mut Session| run(s, "library", json!({"level": "rule"}))["elements"].to_string();
    let mut s = Session::default();
    run(&mut s, "new", json!({}));
    assert!(!rules(&mut s).contains("SetRule"));
    assert!(build_plate(&mut s, "SetRule").is_err(), "no project, no rule");
    let mut s = Session::default();
    run(&mut s, "new", json!({}));
    run(&mut s, "set_project", json!({"project": root.display().to_string()}));
    assert!(rules(&mut s).contains("SetRule"));
    let built = build_plate(&mut s, "SetRule").unwrap_or_else(|e| panic!("{e}"));
    assert!(has_feature(&built, "face"), "{built}");
    run(&mut s, "set_project", json!({}));
    assert!(!rules(&mut s).contains("SetRule"), "no project again");
    let _ = std::fs::remove_dir_all(&root);
}

/// A model with a file keeps the project of its file, whatever `set_project` says.
#[test]
fn the_project_of_the_file_wins() {
    let (a, b) = (project_folder("session_project_a"), project_folder("session_project_b"));
    let mut s = Session::default();
    run(&mut s, "new", json!({"project": a.display().to_string()}));
    put_rule(&mut s, "AMat", "ARule");
    run(&mut s, "save", json!({"path": a.join("part/plate.json").display().to_string()}));
    run(&mut s, "set_project", json!({"project": b.display().to_string()}));
    let rules = run(&mut s, "library", json!({"level": "rule"}))["elements"].to_string();
    assert!(rules.contains("ARule"), "{rules}");
    let built = build_plate(&mut s, "ARule").unwrap_or_else(|e| panic!("{e}"));
    assert!(has_feature(&built, "face"), "{built}");
    let put = run(&mut s, "put_library", json!({"level": "material", "element": {"name": "More", "density": 1}}));
    assert_eq!(std::path::PathBuf::from(put["saved"].as_str().unwrap()), a.join("library/material/More.json"));
    let _ = std::fs::remove_dir_all(&a);
    let _ = std::fs::remove_dir_all(&b);
}

/// `new` without `project` forgets the project of the one before.
#[test]
fn new_without_a_project_has_none() {
    let root = project_folder("session_project_forgot");
    let mut s = Session::default();
    run(&mut s, "new", json!({"project": root.display().to_string()}));
    put_rule(&mut s, "FMat", "FRule");
    run(&mut s, "new", json!({}));
    let rules = run(&mut s, "library", json!({"level": "rule"}))["elements"].to_string();
    assert!(!rules.contains("FRule"), "{rules}");
    let _ = std::fs::remove_dir_all(&root);
}

fn feature_names(s: &mut Session) -> Vec<String> {
    run(s, "inspect", json!({}))["features"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap().to_string()).collect()
}

fn is_modified(s: &mut Session) -> bool {
    run(s, "inspect", json!({}))["modified"].as_bool().unwrap()
}

/// A checkpoint brings back the features, what is modified, and what can be undone; later
/// changes are gone with their undo steps.
#[test]
fn restore_brings_back_features_modified_and_undo() {
    let mut s = Session::default();
    plate(&mut s);
    assert!(is_modified(&mut s));
    let c = s.checkpoint();
    run(&mut s, "add", json!({"name": "later", "op": "transform", "inputs": ["moved"], "translate": [1, 0, 0]}));
    run(&mut s, "add", json!({"name": "later2", "op": "transform", "inputs": ["moved"], "translate": [2, 0, 0]}));
    run(&mut s, "undo", json!({}));
    assert_eq!(feature_names(&mut s), ["plate", "moved", "later"]);
    s.restore(c);
    assert_eq!(feature_names(&mut s), ["plate", "moved"]);
    assert!(is_modified(&mut s));
    // Undo goes through what could be undone at the checkpoint, not the later changes.
    run(&mut s, "undo", json!({}));
    assert_eq!(feature_names(&mut s), ["plate"]);
    run(&mut s, "undo", json!({}));
    assert!(feature_names(&mut s).is_empty());
    let _ = s.execute("undo", &json!({}));
    assert!(feature_names(&mut s).is_empty(), "nothing before the checkpoint's history");
    // And redo is what was undone since, not the later changes.
    run(&mut s, "redo", json!({}));
    run(&mut s, "redo", json!({}));
    assert_eq!(feature_names(&mut s), ["plate", "moved"]);
    let _ = s.execute("redo", &json!({}));
    assert_eq!(feature_names(&mut s), ["plate", "moved"]);
}

#[test]
fn restore_keeps_the_path_and_the_saved_state() {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("checkpoint.json");
    let mut s = Session::default();
    plate(&mut s);
    run(&mut s, "save", json!({"path": path}));
    assert!(!is_modified(&mut s));
    let c = s.checkpoint();
    assert!(!is_modified(&mut s));
    run(&mut s, "edit", json!({"name": "moved", "angle_deg": 30}));
    run(&mut s, "new", json!({}));
    assert!(run(&mut s, "inspect", json!({}))["file"].is_null());
    s.restore(c);
    let i = run(&mut s, "inspect", json!({}));
    assert_eq!(i["modified"], json!(false), "a model with a file reports not modified");
    assert_eq!(i["file"].as_str().map(std::path::PathBuf::from), Some(path.clone()));
    // Saved state is the checkpoint's: an edit then an undo is back to saved.
    run(&mut s, "edit", json!({"name": "moved", "angle_deg": 45}));
    assert!(is_modified(&mut s));
    run(&mut s, "undo", json!({}));
    assert!(!is_modified(&mut s));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn restore_activates_the_level_again() {
    let mut s = Session::default();
    plate(&mut s);
    run(&mut s, "add_level", json!({"name": "variant", "part": "plate"}));
    assert_eq!(s.active(), Some("variant"));
    let c = s.checkpoint();
    run(&mut s, "activate", json!({"level": null}));
    run(&mut s, "add", json!({"name": "later", "op": "transform", "inputs": ["moved"], "translate": [1, 0, 0]}));
    assert_eq!(s.active(), None);
    s.restore(c);
    assert_eq!(s.active(), Some("variant"));
    assert_eq!(run(&mut s, "inspect", json!({}))["level"], json!("variant"));
    assert!(!feature_names(&mut s).contains(&"later".to_string()));
}

#[test]
fn restore_leaves_library_writes() {
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("library_checkpoint");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("part")).unwrap();
    std::fs::write(root.join("datum-project.json"), "{}").unwrap();
    let mut s = Session::default();
    run(&mut s, "save", json!({"path": root.join("part/plate.json")}));
    let c = s.checkpoint();
    run(&mut s, "put_library", json!({"level": "material", "element": {"name": "Ст3", "density": 7850}}));
    s.restore(c);
    let lib = run(&mut s, "library", json!({"level": "material"}));
    assert_eq!(lib["elements"][0]["name"], json!("Ст3"), "{lib}");
    assert!(root.join("library/material/Ст3.json").exists());
}

/// A part without a rule and with no K saved for its blank lays it flat at the K its features
/// were made with: a flange's round relief cut at 0.44 unfolds, not refused as made at another K.
#[test]
fn a_blank_without_a_rule_takes_the_k_its_cuts_were_made_with() {
    let mut s = Session::default();
    let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/sheet_tray.json");
    s.execute("open", &json!({"path": model.display().to_string()})).unwrap();
    for body in ["relieved", "mitred"] {
        assert!(s.flat_of(body).is_ok(), "{body}: {:?}", s.flat_of(body).err());
    }
}

#[test]
fn create_stamp_checks_both_sketches_and_keeps_their_projection() {
    for name in ["stamp-tongue-straight", "stamp-emboss", "stamp-louver", "stamp-dimple-sphere"] {
        let mut s = Session::default();
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../../tests/models/{name}.json"));
        let model: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let part = &model["features"].as_array().unwrap().iter().find(|f| f["op"] == "component").unwrap()["part"];
        for parameter in part["parameters"].as_array().into_iter().flatten() {
            run(&mut s, "set_parameter", parameter.clone());
        }
        for f in part["features"].as_array().unwrap() {
            let mut sketch = f["op"].clone();
            sketch["name"] = f["name"].clone();
            if let Some(inputs) = f.get("inputs") {
                sketch["inputs"] = inputs.clone();
            }
            if let Some(metadata) = f.get("metadata") {
                sketch["metadata"] = metadata.clone();
            }
            if f["name"] == part["forming"]["section"] && part["forming"]["round_section"] == true {
                sketch["metadata"]["stamp.round_section"] = json!(true);
            }
            run(&mut s, "add", sketch);
        }
        let pair = json!({"section": part["forming"]["section"], "boundary": part["forming"]["boundary"]});
        let created = s.execute("create_stamp", &pair).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(created["forming"]["boundary"], pair["boundary"]);
        let projections = |feature: &Value| -> std::collections::BTreeMap<String, datum_ops::Projection> {
            feature["op"].get("project").map(|p| serde_json::from_value(p.clone()).unwrap()).unwrap_or_default()
        };
        for (actual, original) in created["features"].as_array().unwrap().iter().zip(part["features"].as_array().unwrap()) {
            assert_eq!(
                actual["inputs"].as_array().map(Vec::as_slice).unwrap_or_default(),
                original["inputs"].as_array().map(Vec::as_slice).unwrap_or_default()
            );
            assert_eq!(projections(actual), projections(original));
        }
        let boundary = pair["boundary"].as_str().unwrap();
        let original = part["features"].as_array().unwrap().iter().find(|f| f["name"] == boundary).unwrap();
        let curve = original["op"]["sketch"]["metadata"].as_object().unwrap().keys().next().unwrap();
        run(&mut s, "edit_metadata", json!({"name": boundary, "elements": [curve], "set": {"stamp.role": "unknown"}}));
        let error = s.execute("create_stamp", &pair).unwrap_err();
        assert!(error.contains(curve) && error.contains("stamp.role"), "{error}");
    }
}

#[test]
fn insert_stamp_places_on_a_face_or_sketch_point_and_rolls_back_a_failed_drop() {
    let root = project_folder("session_insert_stamp");
    let mut s = Session::default();
    run(&mut s, "new", json!({"project": root}));
    put_rule(&mut s, "StampMat", "StampRule");
    run(
        &mut s,
        "put_library",
        json!({"level": "rule", "element": {
            "name": "StampRule", "material": "StampMat", "kind": "sheet", "thickness": 0.5, "radius": "t", "k_factor": 0.4
        }}),
    );

    let fixture: Value = serde_json::from_str(include_str!("../../../../tests/models/stamp-dimple-sphere.json")).unwrap();
    let features = fixture["features"].as_array().unwrap();
    for feature in &features[..3] {
        run(&mut s, "add", feature.clone());
    }
    run(&mut s, "set_part", json!({"body": "plate", "rule": "StampRule"}));
    let mut part = features[3]["part"].clone();
    part["thumbnail"] = json!({"zoom": 1});
    datum_model::library::parametrize(&mut part, "sketch1 · length l1", "height").unwrap();
    datum_model::library::parametrize(&mut part, "sketch2 · diameter c1", "width").unwrap();
    part["presets"] = json!({"Shallow": {"height": "width / 6"}});
    let face = &features[2]["face"];
    let inspect = s.inspect();
    let free = json!({"name": "forming", "body": "plate", "face": face, "part": part, "at": [40, 30]});
    let mut outside = free.clone();
    outside["at"] = json!([-100, 300]);
    assert!(s.execute("insert_stamp", &outside).is_err());
    assert_eq!(s.inspect(), inspect);

    let mut unknown = free.clone();
    unknown["preset"] = json!("Missing");
    assert_eq!(s.execute("insert_stamp", &unknown).unwrap_err(), "no preset `Missing`");
    assert_eq!(s.inspect(), inspect);

    run(&mut s, "insert_stamp", free.clone());
    assert!(s.value("forming").unwrap().has_stamp());
    let default_hash = s.value("forming").unwrap().body().unwrap().hash();
    let after = s.inspect();
    let placed = after["features"].as_array().unwrap().last().unwrap();
    assert_eq!(placed["inputs"], json!(["plate", "forming_placement"]));
    assert!(placed["part"].get("thumbnail").is_none());
    assert_eq!(placed["part"]["parameters"][0]["value"], 3.0);
    run(&mut s, "undo", json!({}));
    assert_eq!(s.inspect(), inspect);

    let mut selected = free;
    selected["preset"] = json!("Shallow");
    run(&mut s, "insert_stamp", selected.clone());
    assert_ne!(s.value("forming").unwrap().body().unwrap().hash(), default_hash);
    let after = s.inspect();
    let placed = after["features"].as_array().unwrap().last().unwrap();
    assert_eq!(placed["part"]["parameters"], json!([{"name": "height", "value": "width / 6"}, {"name": "width", "value": 15.0}]));
    assert!(placed["part"].get("presets").is_none());
    run(&mut s, "undo", json!({}));
    assert_eq!(s.inspect(), inspect);

    selected["values"] = json!({"height": 2.25});
    run(&mut s, "insert_stamp", selected);
    let after = s.inspect();
    let placed = after["features"].as_array().unwrap().last().unwrap();
    assert_eq!(placed["part"]["parameters"], json!([{"name": "height", "value": 2.25}, {"name": "width", "value": 15.0}]));
    run(&mut s, "undo", json!({}));

    run(&mut s, "insert_stamp", json!({"name": "forming", "body": "plate", "face": face, "part": part, "sketch": "places", "point": "p1"}));
    assert!(s.value("forming").unwrap().has_stamp());
    let after = s.inspect();
    let placed = after["features"].as_array().unwrap().last().unwrap();
    assert_eq!(placed["inputs"], json!(["plate", "places"]));
    assert_eq!(placed["placements"][0]["point"], "p1");
}

fn drawing_flange() -> (Session, datum_model::drawing::DrawingPage, Value) {
    use datum_drawing::dimension::DiameterStyle;
    use datum_model::drawing::dimensions::DimensionView;

    let mut s = Session::default();
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/models/drawing-flange.json");
    run(&mut s, "open", json!({"path":path}));
    let page = s.drawing_pages().unwrap().0.remove(0);
    let target = page.dimension_views[&DimensionView::Front].diameter_targets(DiameterStyle::Inside)[0].0;
    let dimension = json!({"view":"front","diameter_target":format!("{target:?}"),"fraction":0.0625,"placement":[143.,267.]});
    (s, page, dimension)
}

#[test]
fn built_in_drawing_scale_keeps_manual_dimension_placement_and_follows_shift() {
    use datum_model::drawing::{
        DrawingView,
        dimensions::{DimensionView, METADATA_KEY},
    };

    let (mut s, page, dimension) = drawing_flange();
    run(&mut s, "add_drawing_dimension", json!({"sheet": "drawing", "dimension": dimension}));
    let sheet = s.graph().find("drawing").unwrap() as usize;
    let original: [f64; 2] = serde_json::from_value(s.graph().nodes()[sheet].metadata[METADATA_KEY][0]["placement"].clone()).unwrap();
    let old_centres: Vec<(DimensionView, [f64; 2])> =
        page.views.iter().map(|view| (view.key(), page.view_projection(*view).unwrap().view_center(*view))).collect();
    let target = if page.views[0].scale == 4.0 { 2.0 } else { 4.0 };
    let scaled = |scale: f64, shift: [f64; 2]| -> Vec<DrawingView> {
        page.views
            .iter()
            .map(|view| {
                let projection = page.view_projection(*view).unwrap();
                let center = projection.view_center(*view);
                let mut scaled = *view;
                scaled.scale = scale;
                projection.center_on(&mut scaled, center);
                scaled.origin = [scaled.origin[0] + shift[0], scaled.origin[1] + shift[1]];
                scaled
            })
            .collect()
    };

    run(&mut s, "set_drawing_views", json!({"sheet": "drawing", "views": scaled(target, [0.0, 0.0])}));
    let placement: [f64; 2] = serde_json::from_value(s.graph().nodes()[sheet].metadata[METADATA_KEY][0]["placement"].clone()).unwrap();
    assert_eq!(placement, original, "scaling around the view centre moved a manual annotation");
    let updated = s.drawing_pages().unwrap().0.remove(0);
    for (key, center) in &old_centres {
        let view = updated.views.iter().find(|view| view.key() == *key).unwrap();
        assert_eq!(view.scale, target);
        assert_eq!(updated.view_projection(*view).unwrap().view_center(*view), *center);
    }

    run(&mut s, "undo", Value::Null);
    run(&mut s, "set_drawing_views", json!({"sheet": "drawing", "views": scaled(target, [5.0, -2.0])}));
    let placement: [f64; 2] = serde_json::from_value(s.graph().nodes()[sheet].metadata[METADATA_KEY][0]["placement"].clone()).unwrap();
    assert_eq!(placement, [original[0] + 5.0, original[1] - 2.0]);
    let updated = s.drawing_pages().unwrap().0.remove(0);
    for (key, center) in &old_centres {
        let view = updated.views.iter().find(|view| view.key() == *key).unwrap();
        assert_eq!(updated.view_projection(*view).unwrap().view_center(*view), [center[0] + 5.0, center[1] - 2.0]);
    }
}

#[test]
fn drawing_view_move_and_dimensions_share_one_undo_step() {
    use datum_model::drawing::{
        VIEWS_KEY,
        dimensions::{DimensionView, METADATA_KEY},
    };

    let (mut s, mut page, dimension) = drawing_flange();
    run(&mut s, "add_drawing_dimension", json!({"sheet":"drawing","dimension":dimension}));
    let sheet = s.graph().find("drawing").unwrap() as usize;
    let before = s.graph().nodes()[sheet].metadata.clone();
    let front = page.views.iter_mut().find(|v| v.key() == DimensionView::Front).unwrap();
    front.origin[0] += 2.;
    front.origin[1] -= 3.;
    page.views.reverse();
    let params = json!({"sheet":"drawing","views":page.views});
    run(&mut s, "set_drawing_views", params.clone());
    let moved = s.graph().nodes()[sheet].metadata.clone();
    assert_eq!(moved[METADATA_KEY][0]["placement"], json!([145., 264.]));
    assert!(moved.contains_key(VIEWS_KEY));
    let mut missing = params.clone();
    missing["views"][2]["support"] = json!("0");
    assert!(s.execute("set_drawing_views", &missing).unwrap_err().contains("invalid support"));
    let mut invalid = params;
    invalid["views"][0]["origin"] = json!([-500., -500.]);
    assert!(s.execute("set_drawing_views", &invalid).is_err());
    invalid["views"].as_array_mut().unwrap().remove(0);
    assert!(s.execute("set_drawing_views", &invalid).is_err());
    assert_eq!(s.graph().nodes()[sheet].metadata, moved);
    run(&mut s, "undo", Value::Null);
    assert_eq!(s.graph().nodes()[sheet].metadata, before);
    run(&mut s, "redo", Value::Null);
    assert_eq!(s.graph().nodes()[sheet].metadata, moved);
}

#[test]
fn drawing_view_deletion_confirms_descendants_and_dimensions_in_one_undo_step() {
    use datum_model::drawing::{VIEWS_KEY, dimensions::METADATA_KEY};

    let (mut s, page, dimension) = drawing_flange();
    let sheet = s.graph().find("drawing").unwrap() as usize;
    let mut views = json!(page.views);
    views.as_array_mut().unwrap().push(json!({"direction":"front","id":7,"parent":"top","detached":true,"origin":[20.,20.],"scale":1.}));
    run(&mut s, "set_drawing_views", json!({"sheet":"drawing","views":views}));
    run(&mut s, "add_drawing_dimension", json!({"sheet":"drawing","dimension":dimension}));
    let mut request = json!({"sheet":"drawing","view":"top"});
    let preview = run(&mut s, "delete_drawing_view", request.clone());
    assert_eq!(preview["confirm"]["views"].as_array().unwrap().len(), 2);
    assert_eq!(preview["confirm"]["views"][1]["id"], 7);
    assert_eq!(preview["confirm"]["dimensions"], json!([]));
    let mut child = dimension.clone();
    child["view"] = json!({"instance":7});
    child["placement"] = json!([100., 90.]);
    run(&mut s, "add_drawing_dimension", json!({"sheet":"drawing","dimension":child}));
    let before = s.graph().nodes()[sheet].metadata.clone();
    request["confirm"] = preview["confirm"].clone();
    assert!(s.execute("delete_drawing_view", &request).is_err());
    assert_eq!(s.graph().nodes()[sheet].metadata, before);
    let page = s.drawing_pages().unwrap().0.remove(0);
    request["confirm"] = json!(page.view_deletion(datum_model::drawing::dimensions::DimensionView::Top).unwrap());
    assert_eq!(request["confirm"]["dimensions"], json!([child]));
    run(&mut s, "delete_drawing_view", request);
    let after = s.graph().nodes()[sheet].metadata.clone();
    assert_eq!(after[VIEWS_KEY].as_array().unwrap().len(), 2);
    assert_eq!(after[METADATA_KEY], json!([dimension]));
    run(&mut s, "undo", Value::Null);
    assert_eq!(s.graph().nodes()[sheet].metadata, before);
    run(&mut s, "redo", Value::Null);
    assert_eq!(s.graph().nodes()[sheet].metadata, after);

    let mut all = json!({"sheet":"drawing","view":"front"});
    all["confirm"] = run(&mut s, "delete_drawing_view", all.clone())["confirm"].clone();
    run(&mut s, "delete_drawing_view", all);
    assert_eq!(s.graph().nodes()[sheet].metadata[VIEWS_KEY], json!([]));
    assert!(s.drawing_pages().unwrap().0[0].views.is_empty());
    run(&mut s, "set_drawing_views", json!({"sheet":"drawing","views":after[VIEWS_KEY]}));
    assert_eq!(s.drawing_pages().unwrap().0[0].views.len(), 2);
}

#[test]
fn drawing_dimension_repair_requires_an_exact_lost_annotation_and_valid_target() {
    use datum_model::drawing::dimensions::METADATA_KEY;
    let (mut s, _, dimension) = drawing_flange();
    let sheet = s.graph().find("drawing").unwrap() as usize;
    let mut previous = dimension.clone();
    previous["diameter_target"] = json!("00000000000000000000000000000000");
    run(&mut s, "edit_metadata", json!({"target":"feature","name":"drawing","set":{(METADATA_KEY):[previous]}}));
    let params = json!({"sheet":"drawing","previous":previous,"dimension":dimension});
    let mut invalid = params.clone();
    invalid["previous"]["placement"] = json!([1., 2.]);
    assert!(s.execute("replace_drawing_dimension", &invalid).is_err());
    invalid = params.clone();
    invalid["dimension"] = previous.clone();
    assert!(s.execute("replace_drawing_dimension", &invalid).is_err());
    invalid["dimension"]["view"] = json!("top");
    assert!(s.execute("replace_drawing_dimension", &invalid).is_err());
    assert_eq!(s.drawing_pages().unwrap().0[0].unresolved_dimensions.len(), 1);
    run(&mut s, "replace_drawing_dimension", params.clone());
    assert_eq!(s.graph().nodes()[sheet].metadata[METADATA_KEY], json!([dimension]));
    assert!(s.drawing_pages().unwrap().0[0].unresolved_dimensions.is_empty());
    assert!(s.execute("replace_drawing_dimension", &params).is_err());
    run(&mut s, "undo", Value::Null);
    assert_eq!(s.graph().nodes()[sheet].metadata[METADATA_KEY], json!([previous]));
}
