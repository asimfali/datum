use serde_json::{Value, json};

use crate::{Server, base64};

fn call(s: &mut Server, id: u64, method: &str, params: Value) -> Value {
    let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
    serde_json::from_str(&s.handle_line(&line).unwrap()).unwrap()
}

fn tool(s: &mut Server, name: &str, args: Value) -> (bool, Value) {
    let r = call(s, 9, "tools/call", json!({"name": name, "arguments": args}));
    let text = r["result"]["content"][0]["text"].as_str().unwrap().to_string();
    let is_error = r["result"]["isError"] == json!(true);
    (is_error, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

#[test]
fn lifecycle_and_tools() {
    let mut s = Server::default();
    let init = call(&mut s, 1, "initialize", json!({"protocolVersion": "2025-03-26"}));
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(s.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#), None);
    let tools = call(&mut s, 2, "tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["execute", "list_commands", "inspect_model", "mass_properties", "query_topology", "render"]);
    assert!(tools["result"]["tools"].as_array().unwrap().iter().all(|t| t["inputSchema"]["type"] == "object"));

    let add = json!({"name": "plate", "op": "prism", "polygon": [[0, 0], [10, 0], [10, 5], [0, 5]], "z0": 0, "z1": 2});
    let (err, r) = tool(&mut s, "execute", json!({"command": "add", "params": add}));
    assert!(!err);
    assert_eq!(r["computed"], 1);
    let (_, m) = tool(&mut s, "mass_properties", json!({"name": "plate"}));
    assert_eq!(m["volume"], 100.0);
    let (_, q) = tool(&mut s, "query_topology", json!({"name": "plate", "normal": [0, 0, -1]}));
    assert_eq!(q["count"], 1);
}

#[test]
fn errors_are_tool_results_or_protocol_errors() {
    let mut s = Server::default();
    let (err, text) = tool(&mut s, "execute", json!({"command": "add", "params": {"name": "x", "op": "prism", "polygon": [], "z0": 0}}));
    assert!(err, "{text}");
    assert_eq!(call(&mut s, 3, "nope", json!({}))["error"]["code"], -32601);
    assert_eq!(call(&mut s, 4, "tools/call", json!({"name": "nope"}))["error"]["code"], -32602);
    let garbage: Value = serde_json::from_str(&s.handle_line("{not json").unwrap()).unwrap();
    assert_eq!(garbage["error"]["code"], -32700);
}

#[test]
fn base64_matches_rfc_4648() {
    for (raw, encoded) in
        [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")]
    {
        assert_eq!(base64(raw.as_bytes()), encoded);
    }
}

/// `render` answers with a PNG image, or with the reason in text. Skipped where wgpu finds no
/// adapter at all (not even a software one).
#[test]
fn render_returns_a_png() {
    let mut s = Server::default();
    let add = json!({"name": "plate", "op": "prism", "polygon": [[0, 0], [10, 0], [10, 5], [0, 5]], "z0": 0, "z1": 2});
    tool(&mut s, "execute", json!({"command": "add", "params": add}));
    let r = call(&mut s, 5, "tools/call", json!({"name": "render", "arguments": {"view": "top", "width": 64, "height": 48}}));
    let content = &r["result"]["content"][0];
    if r["result"]["isError"] == json!(true) {
        let text = content["text"].as_str().unwrap();
        assert!(text.contains("no GPU adapter"), "{text}");
        eprintln!("skipping: {text}");
        return;
    }
    assert_eq!(content["type"], "image");
    assert_eq!(content["mimeType"], "image/png");
    // The PNG signature, base64-encoded.
    assert!(content["data"].as_str().unwrap().starts_with("iVBORw0KGgo"));
    for bad in [json!({"view": "sideways"}), json!({"features": ["nope"]}), json!({"width": 0})] {
        let (err, text) = tool(&mut s, "render", bad);
        assert!(err, "{text}");
    }
}

/// What an agent does to dimension from a model edge: find the face, list its edges, project one.
#[test]
fn query_edges_and_project_one() {
    let mut s = Server::default();
    let add = json!({"name": "plate", "op": "prism", "polygon": [[0, 0], [10, 0], [10, 5], [0, 5]], "z0": 0, "z1": 2});
    tool(&mut s, "execute", json!({"command": "add", "params": add}));
    let (_, q) = tool(&mut s, "query_topology", json!({"name": "plate", "normal": [0, 0, 1]}));
    let top = q["faces"][0]["id"].as_str().unwrap().to_string();
    let (err, e) = tool(&mut s, "execute", json!({"command": "query_edges", "params": {"name": "plate", "face": top}}));
    assert!(!err && e["count"] == 4, "{e}");
    let bottom = e["edges"].as_array().unwrap().iter().find(|e| e["from"]["point"][1] == 0.0 && e["to"]["point"][1] == 0.0).unwrap();
    let sketch = json!({"name": "mark", "op": "sketch", "inputs": ["plate"], "face": top, "project": {"edge": {"id": bottom["id"]}},
        "sketch": {"points": {"m": [4, 1]}, "constraints": [{"type": "point_line", "point": "m", "line": "edge", "value": 2}],
                   "measures": {"along": {"type": "distance", "points": ["edge.start", "m"]}}}});
    let (err, r) = tool(&mut s, "execute", json!({"command": "add", "params": sketch}));
    assert!(!err && r["failed"] == json!([]), "{r}");
    let (_, m) = tool(&mut s, "inspect_model", json!({}));
    let mark = &m["features"][1]["status"]["sketch"];
    assert_eq!(mark["points"]["m"][1], 2.0, "{mark}");
    assert!(mark["measures"]["along"].as_f64().unwrap() > 0.0, "{mark}");
    // The session wrote down where the edge was when the sketch was added.
    let at = &m["features"][1]["project"]["edge"]["at"];
    assert_eq!(at.as_array().map(Vec::len), Some(2), "{}", m["features"][1]);
}

fn execute(s: &mut Server, command: &str, params: Value) -> Value {
    let (err, r) = tool(s, "execute", json!({"command": command, "params": params}));
    assert!(!err, "{command}: {r}");
    r
}

fn feature<'a>(m: &'a Value, name: &str) -> &'a Value {
    m["features"].as_array().unwrap().iter().find(|f| f["name"] == name).unwrap()
}

/// A rectangle, 10 × 4, the lower left corner fixed: the outline of a plate.
fn rectangle() -> Value {
    json!({"name": "outline", "op": "sketch", "sketch": {
        "points": {"a": [0, 0], "b": [10, 0], "c": [10, 4], "d": [0, 4]},
        "lines": {"bottom": {"from": "a", "to": "b"}, "right": {"from": "b", "to": "c"}, "top": {"from": "c", "to": "d"}, "left": {"from": "d", "to": "a"}},
        "constraints": [{"type": "fix", "point": "a"}, {"type": "horizontal", "line": "bottom"}, {"type": "vertical", "line": "right"},
                        {"type": "horizontal", "line": "top"}, {"type": "vertical", "line": "left"}]}})
}

/// Properties of a sketch's own curves (D276) go through the common registry: an agent marks a
/// line, reads it back, and a bad target or an empty property name writes nothing.
#[test]
fn metadata_of_a_sketch_is_read_and_written_through_execute() {
    let mut s = Server::default();
    execute(&mut s, "add", rectangle());
    let commands = tool(&mut s, "list_commands", json!({})).1;
    let names: Vec<&str> = commands["commands"].as_array().unwrap().iter().filter_map(|c| c["name"].as_str()).collect();
    for name in ["query_metadata", "edit_metadata", "list_metadata_presets"] {
        assert!(names.contains(&name), "`{name}` is not listed");
    }
    let presets = execute(&mut s, "list_metadata_presets", json!({}));
    assert!(presets["presets"].is_array() && presets["diagnostics"].is_array(), "{presets}");
    // Two curves, one role and a free property with a nested JSON value (a null is a value).
    let r = execute(
        &mut s,
        "edit_metadata",
        json!({"name": "outline", "elements": ["bottom", "right"],
               "set": {"stamp.role": "cut", "note": {"depth": 2, "goes": null}}}),
    );
    assert_eq!(r["computed"], json!(0), "no geometry is computed again: {r}");
    let queried = execute(&mut s, "query_metadata", json!({"name": "outline", "elements": ["bottom"]}));
    assert_eq!(queried["elements"][0]["element"], "bottom");
    assert_eq!(queried["elements"][0]["properties"]["stamp.role"], "cut");
    assert_eq!(queried["elements"][0]["properties"]["note"], json!({"depth": 2, "goes": null}));
    // Without `elements`: every marked curve, sorted by name; one with no data is not an error.
    let all = execute(&mut s, "query_metadata", json!({"name": "outline"}));
    let marked: Vec<&str> = all["elements"].as_array().unwrap().iter().map(|e| e["element"].as_str().unwrap()).collect();
    assert_eq!(marked, ["bottom", "right"]);
    let none = execute(&mut s, "query_metadata", json!({"name": "outline", "elements": ["top"]}));
    assert_eq!(none["elements"], json!([{"element": "top", "properties": {}}]));
    // A mark taken off one curve leaves the other; an unknown target or an empty key writes nothing.
    let before = tool(&mut s, "inspect_model", json!({})).1["features"][0].clone();
    for (params, said) in [
        (json!({"name": "outline", "elements": ["bottom"], "set": {"": 1}}), "empty property name"),
        (json!({"name": "outline", "elements": ["bottom", "nothing"], "set": {"x": 1}}), "no sketch primitive"),
        (json!({"name": "outline", "elements": ["bottom"], "set": 3}), "`set` is an object"),
    ] {
        let (err, text) = tool(&mut s, "execute", json!({"command": "edit_metadata", "params": params}));
        assert!(err, "{}: {text}", params["elements"]);
        assert!(text.to_string().contains(said), "{said}: {text}");
    }
    assert_eq!(tool(&mut s, "inspect_model", json!({})).1["features"][0], before, "nothing was written");
    execute(&mut s, "edit_metadata", json!({"name": "outline", "elements": ["bottom"], "remove": ["stamp.role"]}));
    let all = execute(&mut s, "query_metadata", json!({"name": "outline"}));
    assert_eq!(
        all["elements"],
        json!([
            {"element": "bottom", "properties": {"note": {"depth": 2, "goes": null}}},
            {"element": "right", "properties": {"note": {"depth": 2, "goes": null}, "stamp.role": "cut"}}
        ])
    );
}

/// An agent changes a sketch piece by piece, and sees what is still free.
#[test]
fn edit_a_sketch_piece_by_piece() {
    let mut s = Server::default();
    execute(&mut s, "add", rectangle());
    let sketch = |s: &mut Server| tool(s, "inspect_model", json!({})).1["features"][0].clone();
    // Width and height are free: the right side slides along X, the top along Y, the far corner both.
    let free = &sketch(&mut s)["status"]["sketch"]["free"];
    assert_eq!((free["b"].clone(), free["c"].clone(), free["d"].clone()), (json!([1.0, 0.0]), json!("plane"), json!([0.0, 1.0])), "{free}");
    execute(
        &mut s,
        "edit_sketch",
        json!({"name": "outline",
        "add_constraints": [{"type": "horizontal_distance", "points": ["a", "b"], "value": 12}, {"value": 5, "points": ["a", "d"], "type": "vertical_distance"}],
        "measures": {"diagonal": {"type": "distance", "points": ["a", "c"]}}}),
    );
    let f = sketch(&mut s);
    assert_eq!(f["status"]["sketch"]["dof"], 0, "{f}");
    assert_eq!(f["status"]["sketch"]["measures"]["diagonal"], 13.0);
    // Constraints are removed by what they say, whatever the order of their fields.
    execute(
        &mut s,
        "edit_sketch",
        json!({"name": "outline", "remove_constraints": [{"type": "vertical_distance", "points": ["a", "d"], "value": 5.0}],
        "measures": {"diagonal": null}}),
    );
    let f = sketch(&mut s);
    assert_eq!(f["status"]["sketch"]["dof"], 1, "{f}");
    assert!(f["sketch"].get("measures").is_none(), "{f}");
    let (err, r) = tool(&mut s, "execute", json!({"command": "edit_sketch", "params": {"name": "outline", "points": {"z": null}}}));
    assert!(err && r.as_str().unwrap().contains("no `z`"), "{r}");
}

/// Groups: a union of elements, named; a removed element leaves its group, a group left empty
/// goes, a rename follows into it, and removing a group removes no element.
#[test]
fn groups_name_elements_together() {
    let mut s = Server::default();
    execute(&mut s, "add", rectangle());
    execute(&mut s, "edit_sketch", json!({"name": "outline", "groups": {"sides": ["left", "right"], "base": ["bottom"], "corner": ["a", "left"]}}));
    let r = execute(&mut s, "edit_sketch", json!({"name": "outline", "lines": {"bottom": null}}));
    assert!(r["also_removed"].as_array().unwrap().contains(&json!("groups: base")), "{r}");
    execute(&mut s, "rename_in_sketch", json!({"name": "outline", "from": "left", "to": "west"}));
    execute(&mut s, "rename_in_sketch", json!({"name": "outline", "from": "sides", "to": "walls"}));
    let groups = |s: &mut Server| tool(s, "inspect_model", json!({})).1["features"][0]["sketch"]["groups"].clone();
    assert_eq!(groups(&mut s), json!({"walls": ["west", "right"], "corner": ["a", "west"]}));
    execute(&mut s, "edit_sketch", json!({"name": "outline", "groups": {"walls": null}}));
    let m = tool(&mut s, "inspect_model", json!({})).1;
    assert!(feature(&m, "outline")["sketch"]["lines"].get("west").is_some(), "the elements stay");
    for bad in [json!({"top": ["top"]}), json!({"g": ["nothing"]})] {
        let (err, r) = tool(&mut s, "execute", json!({"command": "edit_sketch", "params": {"name": "outline", "groups": bad}}));
        let failed = !feature(&tool(&mut s, "inspect_model", json!({})).1, "outline")["error"].is_null();
        assert!(err || failed, "{bad}: {r}");
        if !err {
            execute(&mut s, "undo", json!({}));
        }
    }
    let r = execute(&mut s, "edit_sketch", json!({"name": "outline", "groups": {"g": []}}));
    assert!(r["also_removed"].as_array().unwrap().contains(&json!("groups: g")), "an empty group goes at once: {r}");
}

/// A pattern for an agent: a plate's outline filled with holes, the totals in `inspect`; a
/// rename of the group follows into the pattern, and the pattern goes with its region.
#[test]
fn a_pattern_fills_a_plate() {
    let mut s = Server::default();
    execute(&mut s, "add", rectangle());
    execute(
        &mut s,
        "edit_sketch",
        json!({"name": "outline", "points": {"h": [30, 0]}, "circles": {"hole": {"center": "h", "diameter": 0.5}},
            "add_constraints": [{"type": "horizontal_distance", "points": ["a", "b"], "value": 10}, {"type": "vertical_distance", "points": ["a", "d"], "value": 4}],
            "groups": {"panel": ["bottom", "right", "top", "left"], "cell": ["hole"]},
            "patterns": {"perf": {"of": "cell", "step": [[1, 0], [0, 1]], "fill": "panel", "clearance": 0.25}}}),
    );
    let totals = |s: &mut Server| tool(s, "inspect_model", json!({})).1["features"][0]["status"]["sketch"]["patterns"].clone();
    // Across 10: centres within 4.5 of the middle, 9 on the whole step; across 4: 3.
    let t = totals(&mut s);
    assert_eq!((t["perf"]["copies"].clone(), t["perf"]["profiles"].clone()), (json!(27), json!(27)), "{t}");
    assert!((t["perf"]["open_share"].as_f64().unwrap() - 27.0 * 0.0625 * std::f64::consts::PI / 40.0).abs() < 1e-12, "{t}");
    execute(&mut s, "rename_in_sketch", json!({"name": "outline", "from": "cell", "to": "punch"}));
    let m = tool(&mut s, "inspect_model", json!({})).1;
    assert_eq!(feature(&m, "outline")["sketch"]["patterns"]["perf"]["of"], "punch");
    let r = execute(&mut s, "edit_sketch", json!({"name": "outline", "groups": {"panel": null}}));
    assert!(r["also_removed"].as_array().unwrap().contains(&json!("patterns: perf")), "{r}");
}

/// A pattern around a point and along a path: renaming the point and the path's group reaches
/// them, an expression in `grow` stays; removing the path removes its pattern.
#[test]
fn patterns_around_and_along_follow_renames() {
    let mut s = Server::default();
    execute(&mut s, "add", rectangle());
    execute(&mut s, "set_parameter", json!({"name": "c", "value": 0.1}));
    execute(
        &mut s,
        "edit_sketch",
        json!({"name": "outline", "points": {"h": [4, 2], "k": [2, 1], "o": [5, 2], "p": [1, 0.5], "q": [9, 0.5]},
            "circles": {"hole": {"center": "h", "diameter": 0.2}, "pin": {"center": "k", "diameter": 0.2}},
            "lines": {"guide": {"from": "p", "to": "q", "construction": true}}, "groups": {"rail": ["guide"]},
            "add_constraints": [{"type": "horizontal_distance", "points": ["a", "b"], "value": 10}, {"type": "vertical_distance", "points": ["a", "d"], "value": 4}],
            "patterns": {"ring": {"of": "hole", "around": {"center": "o", "count": 4}},
                         "row": {"of": "pin", "along": {"path": "rail", "step": 1, "count": 3, "grow": "c"}}}}),
    );
    let t = tool(&mut s, "inspect_model", json!({})).1["features"][0]["status"]["sketch"]["patterns"].clone();
    assert_eq!((t["ring"]["copies"].clone(), t["row"]["copies"].clone()), (json!(4), json!(3)), "{t}");
    execute(&mut s, "rename_in_sketch", json!({"name": "outline", "from": "o", "to": "hub"}));
    execute(&mut s, "rename_in_sketch", json!({"name": "outline", "from": "rail", "to": "track"}));
    let m = tool(&mut s, "inspect_model", json!({})).1;
    let patterns = &feature(&m, "outline")["sketch"]["patterns"];
    assert_eq!(patterns["ring"]["around"]["center"], "hub");
    assert_eq!((patterns["row"]["along"]["path"].clone(), patterns["row"]["along"]["grow"].clone()), (json!("track"), json!("c")), "{patterns}");
    let r = execute(&mut s, "edit_sketch", json!({"name": "outline", "lines": {"guide": null}}));
    assert!(r["also_removed"].as_array().unwrap().contains(&json!("patterns: row")), "{r}");
}

/// Renaming the line a side face is named after: the sketch on that face and its projected edge
/// are found again by their geometry, and nothing downstream breaks.
#[test]
fn rename_keeps_downstream_references() {
    let mut s = Server::default();
    execute(&mut s, "add", rectangle());
    execute(&mut s, "add", json!({"name": "plate", "op": "extrude", "mode": "new", "inputs": ["outline"], "z0": 0, "z1": 3}));
    let (_, q) = tool(&mut s, "query_topology", json!({"name": "plate", "normal": [-1, 0, 0]}));
    let side = q["faces"][0]["id"].as_str().unwrap().to_string();
    let edges = execute(&mut s, "query_edges", json!({"name": "plate", "face": side.clone()}));
    let top_edge =
        edges["edges"].as_array().unwrap().iter().find(|e| e["from"]["point"][2] == 3.0 && e["to"]["point"][2] == 3.0).unwrap()["id"].clone();
    execute(
        &mut s,
        "add",
        json!({"name": "slot", "op": "sketch", "inputs": ["plate"], "face": side, "project": {"rim": {"id": top_edge}},
        "sketch": {"points": {"p": [1, 1]}, "constraints": [{"type": "point_line", "point": "p", "line": "rim", "value": 1}]}}),
    );
    let r = execute(&mut s, "rename_in_sketch", json!({"name": "outline", "from": "left", "to": "edge_side"}));
    assert_eq!((r["lost"].clone(), r["failed"].clone(), r["features_with_ids_found_again"].clone()), (json!([]), json!([]), json!(1)), "{r}");
    let m = tool(&mut s, "inspect_model", json!({})).1;
    let slot = feature(&m, "slot");
    assert_ne!(slot["face"], json!(side), "the side face is named after the line: its ID changed");
    assert!(slot["status"]["sketch"]["points"]["p"].is_array(), "{slot}");
    assert!(feature(&m, "outline")["sketch"]["lines"].get("edge_side").is_some());
    // Points too, and a projection with its points.
    execute(&mut s, "rename_in_sketch", json!({"name": "slot", "from": "rim", "to": "brim"}));
    let m = tool(&mut s, "inspect_model", json!({})).1;
    assert_eq!(feature(&m, "slot")["sketch"]["constraints"][0]["line"], "brim");
    assert!(feature(&m, "slot")["status"]["sketch"]["points"].get("brim.start").is_some());
    for bad in [
        json!({"name": "outline", "from": "a", "to": "b"}),
        json!({"name": "outline", "from": "x", "to": "y"}),
        json!({"name": "outline", "from": "a", "to": "p.q"}),
    ] {
        assert!(tool(&mut s, "execute", json!({"command": "rename_in_sketch", "params": bad})).0);
    }
}

/// A sheet starts from a named point of its path: the rename follows it there.
#[test]
fn rename_follows_into_a_sheet() {
    let mut s = Server::default();
    execute(
        &mut s,
        "add",
        json!({"name": "path", "op": "sketch", "sketch": {
        "points": {"a": [0, 0], "b": [20, 0], "c": [20, 15]},
        "lines": {"base": {"from": "a", "to": "b"}, "wall": {"from": "b", "to": "c"}}}}),
    );
    execute(
        &mut s,
        "add",
        json!({"name": "bent", "op": "sheet", "inputs": ["path"], "thickness": 1, "radius": 1, "side": "left", "z0": 0, "z1": 10, "start": "a"}),
    );
    let r = execute(&mut s, "rename_in_sketch", json!({"name": "path", "from": "a", "to": "start"}));
    assert_eq!(r["failed"], json!([]), "{r}");
    let m = tool(&mut s, "inspect_model", json!({})).1;
    assert_eq!(feature(&m, "bent")["start"], "start");
    // `origin` is the model's origin in every sketch: no point is renamed to it.
    assert!(tool(&mut s, "execute", json!({"command": "rename_in_sketch", "params": {"name": "path", "from": "b", "to": "origin"}})).0);
}

/// A flange reaches a flat face of another body (D305): `add` resolves the body named in
/// `to_face.from`, and an `edit` keeps it an input and rebuilds.
#[test]
fn a_flange_reaches_a_face() {
    let mut s = Server::default();
    let model: Value = serde_json::from_str(include_str!("../../../tests/models/flange-to-face.json")).unwrap();
    for f in model["features"].as_array().unwrap() {
        let r = execute(&mut s, "add", f.clone());
        assert_eq!(r["failed"], json!([]), "{}: {r}", f["name"]);
    }
    let before = tool(&mut s, "mass_properties", json!({"name": "flange1"})).1;
    // Another height: the wall is longer, and the body it reaches stays an input.
    let r = execute(&mut s, "edit", json!({"name": "flange1", "height": 30}));
    assert_eq!(r["failed"], json!([]), "{r}");
    let after = tool(&mut s, "mass_properties", json!({"name": "flange1"})).1;
    assert_ne!(before["volume"], after["volume"]);
    let m = tool(&mut s, "inspect_model", json!({})).1;
    assert_eq!(feature(&m, "flange1")["inputs"], json!(["sheet2", "sheet1"]));
    assert_eq!(feature(&m, "flange1")["to_face"]["from"], "sheet1");
    // Clearing the mode: an edit with `to_face: null` drops the body from the inputs and builds
    // the wall by `height` and `angle` again.
    let r = execute(&mut s, "edit", json!({"name": "flange1", "to_face": null}));
    assert_eq!(r["failed"], json!([]), "{r}");
    let m = tool(&mut s, "inspect_model", json!({})).1;
    assert_eq!(feature(&m, "flange1")["inputs"], json!(["sheet2"]));
    assert!(feature(&m, "flange1")["to_face"].is_null());
    let cleared = tool(&mut s, "mass_properties", json!({"name": "flange1"})).1;
    assert!(cleared["volume"].as_f64().unwrap() > 0.0);
}

/// A flange reaches a face from the side edge of a flat sheet too (D311): `add` builds the strip
/// and the wall on it, an `edit` keeps the body an input, `to_face: null` clears the mode.
#[test]
fn a_side_edge_reaches_a_face() {
    let mut s = Server::default();
    let model: Value = serde_json::from_str(include_str!("../../../tests/models/flange-to-face-side.json")).unwrap();
    for f in model["features"].as_array().unwrap() {
        let r = execute(&mut s, "add", f.clone());
        assert_eq!(r["failed"], json!([]), "{}: {r}", f["name"]);
    }
    // The sheet is lengthened by the strip to the bend and turned up beyond it: more metal than
    // the sheet alone, and the wall reaches the face.
    let sheet = tool(&mut s, "mass_properties", json!({"name": "flat_sheet"})).1;
    let before = tool(&mut s, "mass_properties", json!({"name": "flange_to_face"})).1;
    assert!(before["volume"].as_f64().unwrap() > sheet["volume"].as_f64().unwrap(), "{before} against {sheet}");
    // The gap is absolute: 3 moves the wall off the face; the body it reaches stays an input.
    let m = tool(&mut s, "inspect_model", json!({})).1;
    let face = feature(&m, "flange_to_face")["to_face"]["face"].clone();
    let r = execute(&mut s, "edit", json!({"name": "flange_to_face", "to_face": {"face": face, "from": "target_plate", "gap": 3.0}}));
    assert_eq!(r["failed"], json!([]), "{r}");
    let after = tool(&mut s, "mass_properties", json!({"name": "flange_to_face"})).1;
    assert_ne!(before["volume"], after["volume"]);
    let m = tool(&mut s, "inspect_model", json!({})).1;
    assert_eq!(feature(&m, "flange_to_face")["inputs"], json!(["flat_sheet", "target_plate"]));
    assert_eq!(feature(&m, "flange_to_face")["to_face"]["from"], "target_plate");
    let r = execute(&mut s, "edit", json!({"name": "flange_to_face", "flip": true}));
    assert_eq!(r["failed"], json!([]), "{r}");
    let m = tool(&mut s, "inspect_model", json!({})).1;
    assert_eq!(feature(&m, "flange_to_face")["to_face"]["face"], face);
    let aside = tool(&mut s, "mass_properties", json!({"name": "flange_to_face"})).1;
    assert_ne!(aside["volume"], after["volume"], "the wall turned the other way");
    assert!(aside["volume"].as_f64().unwrap() > 0.0);
    // Clearing the mode: the wall goes by the height and a right angle again, the body no input.
    let r = execute(&mut s, "edit", json!({"name": "flange_to_face", "to_face": null}));
    assert_eq!(r["failed"], json!([]), "{r}");
    let m = tool(&mut s, "inspect_model", json!({})).1;
    assert_eq!(feature(&m, "flange_to_face")["inputs"], json!(["flat_sheet"]));
    assert!(feature(&m, "flange_to_face")["to_face"].is_null());
    let cleared = tool(&mut s, "mass_properties", json!({"name": "flange_to_face"})).1;
    assert!(cleared["volume"].as_f64().unwrap() > 0.0);
}

/// Each change is one step back; a command that fails changes nothing.
#[test]
fn undo_redo_and_whole_commands() {
    let mut s = Server::default();
    execute(&mut s, "add", rectangle());
    execute(
        &mut s,
        "edit_sketch",
        json!({"name": "outline", "add_constraints": [{"type": "horizontal_distance", "points": ["a", "b"], "value": 12}]}),
    );
    // The solver converges to 1e-12 of the size: compare to the millimetre's millionth.
    let width = |s: &mut Server| {
        (tool(s, "inspect_model", json!({})).1["features"][0]["status"]["sketch"]["points"]["b"][0].as_f64().unwrap() * 1e6).round() / 1e6
    };
    assert_eq!(width(&mut s), 12.0);
    execute(&mut s, "undo", json!({}));
    assert_eq!(width(&mut s), 10.0);
    execute(&mut s, "redo", json!({}));
    assert_eq!(width(&mut s), 12.0);
    // Removing a point takes its lines and their constraints with it, in one step.
    let r = execute(&mut s, "edit_sketch", json!({"name": "outline", "points": {"b": null}}));
    assert_eq!(r["also_removed"], json!(["lines: bottom", "lines: right", "constraints: 3"]), "{r}");
    execute(&mut s, "undo", json!({}));
    assert_eq!(width(&mut s), 12.0);
    // A rename refused halfway (the name is taken) leaves the model as it was.
    assert!(tool(&mut s, "execute", json!({"command": "rename_in_sketch", "params": {"name": "outline", "from": "a", "to": "b"}})).0);
    execute(&mut s, "undo", json!({}));
    assert_eq!(width(&mut s), 10.0, "the refused rename was no step");
    execute(&mut s, "undo", json!({}));
    assert!(tool(&mut s, "execute", json!({"command": "undo", "params": {}})).0, "nothing left to undo");
    // The sketch plane is reported: the window looks at it, an agent places things on it.
    execute(&mut s, "redo", json!({}));
    let m = tool(&mut s, "inspect_model", json!({})).1;
    assert_eq!(m["features"][0]["status"]["sketch"]["frame"]["normal"], json!([0.0, 0.0, 1.0]));
}

/// An edit that turns holes into discs beside the plate says so: no dimension shows it.
#[test]
fn shape_changes_are_reported() {
    let mut s = Server::default();
    let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/symmetric_plate.json");
    execute(&mut s, "open", json!({"path": model.display().to_string()}));
    // Narrower than the holes are apart: both end up outside the plate.
    let r = execute(&mut s, "set_parameter", json!({"name": "w", "value": 30}));
    let change = json!([{"feature": "plate", "before": {"pieces": 1, "through_holes": 2}, "after": {"pieces": 3, "through_holes": 0}}]);
    assert_eq!(r["shape_changed"], change, "{r}");
    // A dimension that keeps the shape says nothing more.
    let r = execute(&mut s, "set_parameter", json!({"name": "h", "value": 45}));
    assert!(r.get("shape_changed").is_none(), "{r}");
    let r = execute(&mut s, "undo", json!({}));
    assert!(r.get("shape_changed").is_none(), "undo is no edit to report: {r}");
}

#[test]
fn a_title_is_set_and_inspected() {
    let mut s = Server::default();
    let add = json!({"name": "plate", "op": "prism", "polygon": [[0, 0], [10, 0], [10, 5], [0, 5]], "z0": 0, "z1": 2});
    tool(&mut s, "execute", json!({"command": "add", "params": add}));
    let (err, _) = tool(&mut s, "execute", json!({"command": "set_title", "params": {"name": "plate", "title": "Пластина"}}));
    assert!(!err);
    let (_, m) = tool(&mut s, "inspect_model", json!({}));
    assert_eq!(m["features"][0]["title"], "Пластина");
    let (err, e) = tool(&mut s, "mass_properties", json!({"name": "Пластина"}));
    assert!(err && e.as_str().unwrap().contains("title of feature `plate`"), "{e}");
}

#[test]
fn drawing_command_edits_standalone_and_leaves_model_history() {
    let dir = std::env::temp_dir().join(format!("mcadr-mcp-drawing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let drawing = dir.join("standalone.drawing.json");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/drawings/standalone.drawing.json");
    std::fs::copy(&fixture, &drawing).unwrap();
    let pdf = dir.join("standalone.pdf");

    let mut s = Server::default();
    let add = json!({"name": "plate", "op": "prism", "polygon": [[0, 0], [10, 0], [10, 5], [0, 5]], "z0": 0, "z1": 2});
    tool(&mut s, "execute", json!({"command": "add", "params": add}));
    let before = tool(&mut s, "inspect_model", json!({})).1;

    let commands = tool(&mut s, "list_commands", json!({})).1;
    let drawing_command = commands["commands"].as_array().unwrap().iter().find(|c| c["name"] == "drawing").unwrap();
    assert_eq!(drawing_command["params"]["type"], "object", "{drawing_command}");
    assert!(drawing_command["params"].to_string().contains("rename_sheet"), "{drawing_command}");
    assert!(drawing_command["params"].to_string().contains("rename_section"), "{drawing_command}");
    assert!(drawing_command["description"].as_str().unwrap().contains("rename_section"), "{drawing_command}");

    let original = std::fs::read(&drawing).unwrap();
    let (err, rejected) = tool(&mut s, "execute", json!({"command": "drawing", "params": {"path": drawing, "level": "missing"}}));
    assert!(err, "unknown parameter `level` was accepted: {rejected}");
    assert!(rejected.to_string().contains("level"), "{rejected}");
    assert_eq!(std::fs::read(&drawing).unwrap(), original, "rejected command touched the drawing");

    let (err, result) = tool(
        &mut s,
        "execute",
        json!({"command": "drawing", "params": {
            "path": drawing,
            "edits": [
                {"op": "rename_sheet", "index": 0, "name": "main"},
                {"op": "add_sheet", "standard": "ESKD", "format": "A3"},
                {"op": "update_sheet_format", "index": 0, "format": "A3", "orientation": "landscape"}
            ],
            "save": true,
            "pdf": pdf,
            "monochrome": true,
            "thin_lines": false
        }}),
    );
    assert!(!err, "{result}");
    assert_eq!(result["saved"], json!(true));
    assert_eq!(result["pages"], json!(2));
    assert_eq!(result["sheets"].as_array().unwrap().len(), 2);
    assert_eq!(result["sheets"][0]["name"], json!("main"));
    assert_eq!(result["sheets"][0]["orientation"], json!("landscape"));
    assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF-"));

    let after = tool(&mut s, "inspect_model", json!({})).1;
    assert_eq!(after, before, "drawing command changed the model");
    let (err, _) = tool(&mut s, "execute", json!({"command": "undo", "params": {}}));
    assert!(!err);
    let undone = tool(&mut s, "inspect_model", json!({})).1;
    assert_eq!(undone["features"].as_array().map(Vec::len), Some(0), "{undone}");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn extract_drawing_command_moves_embedded_sheets_and_is_listed() {
    let dir = std::env::temp_dir().join(format!("mcadr-mcp-extract-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("Деталь.json");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/drawing-flange.json");
    std::fs::copy(&fixture, &source).unwrap();
    let original = std::fs::read(&source).unwrap();
    let mut s = Server::default();
    let commands = tool(&mut s, "list_commands", json!({})).1;
    let command = commands["commands"].as_array().unwrap().iter().find(|c| c["name"] == "extract_drawing").unwrap();
    assert_eq!(command["params"]["type"], "object", "{command}");
    assert!(command["params"].to_string().contains("model"), "{command}");
    assert!(command["params"].to_string().contains("drawing"), "{command}");

    let (err, result) = tool(&mut s, "execute", json!({"command": "extract_drawing", "params": {"path": source}}));
    assert!(!err, "{result}");
    assert_eq!(result["sheets"], json!(1));
    assert!(dir.join("Деталь.mpt").is_file());
    assert!(dir.join("Деталь.mdw").is_file());
    assert_eq!(std::fs::read(&source).unwrap(), original, "extraction changed the source");

    // A repeated transfer refuses existing outputs and leaves them alone.
    let mpt = std::fs::read(dir.join("Деталь.mpt")).unwrap();
    let mdw = std::fs::read(dir.join("Деталь.mdw")).unwrap();
    let (err, refused) = tool(&mut s, "execute", json!({"command": "extract_drawing", "params": {"path": source}}));
    assert!(err, "{refused}");
    assert!(refused.as_str().is_some_and(|message| message.contains("already exists")), "{refused}");
    assert_eq!(std::fs::read(dir.join("Деталь.mpt")).unwrap(), mpt);
    assert_eq!(std::fs::read(dir.join("Деталь.mdw")).unwrap(), mdw);
    let _ = std::fs::remove_dir_all(dir);
}
