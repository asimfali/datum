//! Standalone groups organize existing body features without changing the body history.
#![allow(clippy::unwrap_used, clippy::panic)] // helpers outside #[test] functions

use std::path::Path;

use datum_model::Session;
use serde_json::{Value, json};

fn run(session: &mut Session, command: &str, params: Value) {
    let reply = session.execute(command, &params).unwrap_or_else(|error| panic!("{command}: {error}"));
    if let Some(failed) = reply.get("failed") {
        assert_eq!(failed, &json!([]), "{command}: {reply}");
    }
}

fn feature(session: &Session, name: &str) -> Value {
    session.inspect()["features"].as_array().unwrap().iter().find(|feature| feature["name"] == name).unwrap().clone()
}

fn members(session: &Session) -> Value {
    feature(session, "details")["members"].clone()
}

fn final_body_hash(session: &Session) -> [u8; 32] {
    let graph = session.graph();
    assert_eq!(session.evaluation().finals(graph), [graph.find("punched").unwrap()]);
    session.value("punched").unwrap().body().unwrap().hash()
}

#[test]
fn a_group_preserves_its_body_and_members_through_edits_and_reopening() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/sheet_pattern_cuts.json");
    let mut session = Session::default();
    run(&mut session, "open", json!({"path": fixture}));
    run(&mut session, "remove", json!({"name": "blank"}));
    run(&mut session, "remove", json!({"name": "grid"}));
    let initial = final_body_hash(&session);

    run(&mut session, "feature_group", json!({"name": "details", "members": ["punched", "l"]}));
    assert_eq!(members(&session), json!(["l", "punched"]));
    assert_eq!(final_body_hash(&session), initial);
    for member in ["punched", "details"] {
        let result = session.execute("feature_group", &json!({"name": "another", "members": [member]}));
        assert!(result.is_err(), "{result:?}");
        assert!(session.graph().find("another").is_none());
    }

    run(&mut session, "feature_group", json!({"name": "details", "members": ["punched"], "editing": true}));
    assert_eq!(members(&session), json!(["punched"]));
    assert_eq!(final_body_hash(&session), initial);

    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(tmp).unwrap();
    let saved = tmp.join("feature_groups.json");
    run(&mut session, "save", json!({"path": saved}));

    let mut reopened = Session::default();
    run(&mut reopened, "open", json!({"path": saved}));
    assert_eq!(members(&reopened), json!(["punched"]));
    assert_eq!(final_body_hash(&reopened), initial);
    run(&mut reopened, "remove", json!({"name": "details"}));
    assert!(reopened.graph().find("details").is_none());
    assert!(reopened.value("l").unwrap().body().is_some());
    assert_eq!(final_body_hash(&reopened), initial);
}

#[test]
fn an_edge_group_preserves_topology_references_and_the_final_body() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/sheet_pattern_cuts.json");
    let mut session = Session::default();
    run(&mut session, "open", json!({"path": fixture}));
    run(&mut session, "remove", json!({"name": "blank"}));
    run(&mut session, "remove", json!({"name": "grid"}));
    let initial = final_body_hash(&session);
    let body = session.value("punched").unwrap().body().unwrap();
    let [first, second] = [0, 1].map(|i| format!("{:?}", body.edges()[i].id));
    let absent = (0..).map(datum_brep::TopoId).find(|id| body.edges().iter().all(|edge| edge.id != *id)).unwrap();

    run(&mut session, "feature_group", json!({"name": "rim", "body": "punched", "edges": [second, first]}));
    let group = feature(&session, "rim");
    assert_eq!(group["op"], "feature_group");
    assert_eq!(group["inputs"], json!(["punched"]));
    assert_eq!(group["edges"], json!([first, second]));
    assert_eq!(final_body_hash(&session), initial);

    let invalid = json!({"name": "rim", "body": "punched", "edges": [format!("{absent:?}")], "editing": true});
    assert!(session.execute("feature_group", &invalid).is_err());
    assert_eq!(feature(&session, "rim")["edges"], json!([first, second]));
    run(&mut session, "feature_group", json!({"name": "rim", "body": "punched", "edges": [second], "editing": true}));
    assert_eq!(final_body_hash(&session), initial);

    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(tmp).unwrap();
    let saved = tmp.join("feature_group_edges.json");
    run(&mut session, "save", json!({"path": saved}));
    let mut reopened = Session::default();
    run(&mut reopened, "open", json!({"path": saved}));
    assert_eq!(feature(&reopened, "rim")["edges"], json!([second]));
    assert_eq!(final_body_hash(&reopened), initial);
}

#[test]
fn sheet_patterns_and_mirrors_follow_changes_to_their_source_group() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/mirror_sheet_cuts.json");
    for (command, fields) in
        [("pattern_cuts", json!({"count_x": 2, "count_y": 1, "step_x": 10, "step_y": 0})), ("mirror_cuts", json!({"base": "yz"}))]
    {
        let mut session = Session::default();
        run(&mut session, "open", json!({"path": fixture}));
        run(&mut session, "remove", json!({"name": "flat"}));
        run(&mut session, "remove", json!({"name": "mirror1"}));
        let face = feature(&session, "sketch3")["face"].as_str().unwrap().to_owned();
        run(&mut session, "edit_sketch", json!({"name": "sketch3", "points": {"p1": [-30, -12]}}));
        run(
            &mut session,
            "add",
            json!({
                "name": "second_sketch", "op": "sketch", "inputs": ["extrude1"], "face": face,
                "sketch": {"points": {"p": [-20, 12]}, "circles": {"c": {"center": "p", "diameter": 4}}}
            }),
        );
        run(
            &mut session,
            "add",
            json!({"name": "second_cut", "op": "extrude", "inputs": ["extrude1", "second_sketch"], "mode": "cut", "through": true, "wall": true}),
        );
        run(&mut session, "feature_group", json!({"name": "group1", "members": ["extrude1"]}));
        let mut params = json!({"name": "result", "body": "second_cut", "sources": ["group1"]});
        params.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        run(&mut session, command, params);
        let holes = |session: &Session| {
            let body = session.value("result").unwrap().body().unwrap();
            datum_ops::unfold(body, &face, 0.44).unwrap().counts()[2]
        };
        let source = json!(["group1"]);
        assert_eq!(feature(&session, "result")["sources"], source);
        assert_eq!(holes(&session), 3, "{command}");

        run(&mut session, "feature_group", json!({"name": "group1", "members": ["extrude1", "second_cut"], "editing": true}));
        assert_eq!(feature(&session, "result")["sources"], source);
        assert_eq!(holes(&session), 4, "{command}");
        let hash = session.value("result").unwrap().body().unwrap().hash();

        let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
        std::fs::create_dir_all(tmp).unwrap();
        let saved = tmp.join(format!("feature_group_{command}.json"));
        run(&mut session, "save", json!({"path": saved}));
        let mut reopened = Session::default();
        run(&mut reopened, "open", json!({"path": saved}));
        assert_eq!(feature(&reopened, "result")["sources"], source);
        assert_eq!(reopened.value("result").unwrap().body().unwrap().hash(), hash);

        run(&mut reopened, "feature_group", json!({"name": "group1", "members": ["second_cut"], "editing": true}));
        assert_eq!(feature(&reopened, "result")["sources"], source);
        assert_eq!(holes(&reopened), 3, "{command}");
    }
}

#[test]
fn grouped_array_and_mirror_repeat_the_join_cut_and_both_fillets() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/sheet_group_finishes.json");
    let volume = |session: &Session, name| session.value(name).unwrap().body().unwrap().volume();
    let fillets = |session: &Session, name| {
        session
            .value(name)
            .unwrap()
            .body()
            .unwrap()
            .faces()
            .iter()
            .filter(|face| matches!(face.surface, datum_brep::Surface::Cylinder(cylinder) if (cylinder.radius - 1.2).abs() < 1e-9))
            .count()
    };
    for result in ["pattern1", "mirror1"] {
        let mut session = Session::default();
        run(&mut session, "open", json!({"path": fixture}));
        if result == "mirror1" {
            run(&mut session, "remove", json!({"name": "pattern1"}));
            run(&mut session, "add", json!({"name": "symmetry", "op": "plane", "base": "xy", "offset": 25}));
            run(&mut session, "mirror_cuts", json!({"name": result, "body": "edge_finish2", "sources": ["group1"], "support": "symmetry"}));
        }
        let source = json!(["group1"]);
        let original = volume(&session, "edge_finish2");
        let group_delta = original - volume(&session, "sheet1");
        let second_fillet_delta = original - volume(&session, "edge_finish1");
        assert_eq!(feature(&session, result)["sources"], source);
        assert_eq!(fillets(&session, "edge_finish2"), 2);
        assert_eq!(fillets(&session, result), 4, "{result}");
        let expected = original + group_delta;
        let actual = volume(&session, result);
        assert!((actual - expected).abs() < 1e-7, "{result}: got {actual}, expected {expected}");

        let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
        std::fs::create_dir_all(tmp).unwrap();
        let saved = tmp.join(format!("sheet_group_finishes_{result}.json"));
        run(&mut session, "save", json!({"path": saved}));
        let mut reopened = Session::default();
        run(&mut reopened, "open", json!({"path": saved}));
        assert_eq!(feature(&reopened, result)["sources"], source);
        assert_eq!(fillets(&reopened, result), 4, "{result} after reopening");

        run(&mut reopened, "feature_group", json!({"name": "group1", "members": ["extrude1", "extrude2", "edge_finish1"], "editing": true}));
        assert_eq!(feature(&reopened, result)["sources"], source);
        assert_eq!(fillets(&reopened, result), 3, "{result} after editing its reopened source group");
        let edited = volume(&reopened, result);
        let expected = expected - second_fillet_delta;
        assert!((edited - expected).abs() < 1e-7, "{result} after editing: got {edited}, expected {expected}");
    }
}

#[test]
fn grouped_array_finishes_corners_on_the_bend() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/sheet_group_finishes.json");
    let mut session = Session::default();
    run(&mut session, "open", json!({"path": fixture}));
    for (step, count, on_bend, seam_splits) in [(13, 4, false, 0), (13, 5, true, 0), (15, 4, true, 0), (15, 8, true, 1)] {
        run(&mut session, "edit", json!({"name": "pattern1", "step_x": step, "count_x": count}));
        let body = session.value("pattern1").unwrap().body().unwrap();
        body.validate().unwrap();
        let mut rolled = 0;
        let mut flat = 0;
        for face in body.faces() {
            match face.surface {
                datum_brep::Surface::Cylinder(cylinder) if (cylinder.radius - 1.2).abs() < 1e-9 => flat += 1,
                datum_brep::Surface::Wall(wall)
                    if wall.arc.is_some_and(|arc| {
                        let x = wall.from.x - arc.center.x;
                        let y = wall.from.y - arc.center.y;
                        (x * x + y * y - 1.2 * 1.2).abs() < 1e-9
                    }) =>
                {
                    rolled += 1;
                }
                _ => {}
            }
        }
        assert_eq!(rolled > 0, on_bend, "unexpected rolled finish at step {step} with {count} instances");
        assert_eq!(flat + rolled, 2 * count + seam_splits, "unexpected number of finish faces at step {step} with {count} instances");
    }
}

#[test]
fn a_flange_mirror_follows_its_feature_group_through_edits_and_reopening() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/sheet_mirror_flange_group.json");
    let mut reference = Session::default();
    run(&mut reference, "open", json!({"path": fixture}));
    let direct_hash = reference.value("mirror1").unwrap().body().unwrap().hash();

    let mut session = Session::default();
    run(&mut session, "open", json!({"path": fixture}));
    run(&mut session, "remove", json!({"name": "blank"}));
    run(&mut session, "remove", json!({"name": "mirror1"}));
    run(&mut session, "feature_group", json!({"name": "group1", "members": ["flange1", "extrude1", "pattern1"]}));
    run(&mut session, "add", json!({"name": "midplane", "op": "plane", "base": "xz", "offset": -50}));
    run(&mut session, "mirror_cuts", json!({"name": "mirror1", "body": "pattern1", "sources": ["group1"], "auto": true}));

    let mirrored = feature(&session, "mirror1");
    assert_eq!(mirrored["op"], "mirror_flange");
    assert_eq!(mirrored["sources"], json!(["group1"]));
    assert_eq!(mirrored["auto"], json!(true));
    let full_body = session.value("mirror1").unwrap().body().unwrap();
    full_body.validate().unwrap();
    assert_eq!(full_body.hash(), direct_hash);
    let full_volume = full_body.volume();

    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(tmp).unwrap();
    let saved = tmp.join("feature_group_mirror_flange.json");
    run(&mut session, "save", json!({"path": saved}));

    let mut reopened = Session::default();
    run(&mut reopened, "open", json!({"path": saved}));
    assert_eq!(feature(&reopened, "mirror1")["sources"], json!(["group1"]));
    assert_eq!(feature(&reopened, "mirror1")["auto"], json!(true));
    assert_eq!(reopened.value("mirror1").unwrap().body().unwrap().hash(), direct_hash);

    run(&mut reopened, "feature_group", json!({"name": "group1", "members": ["flange1"], "editing": true}));
    let flange_only = reopened.value("mirror1").unwrap().body().unwrap();
    flange_only.validate().unwrap();
    assert!(flange_only.volume() > full_volume, "removing cuts from group1 should fill the mirrored flange holes");

    run(&mut reopened, "feature_group", json!({"name": "group1", "members": ["flange1", "extrude1", "pattern1"], "editing": true}));
    assert_eq!(reopened.value("mirror1").unwrap().body().unwrap().hash(), direct_hash);

    run(&mut reopened, "mirror_cuts", json!({"name": "mirror1", "body": "pattern1", "sources": ["group1"], "support": "midplane", "editing": true}));
    assert_eq!(feature(&reopened, "mirror1")["sources"], json!(["group1"]));
    assert_eq!(feature(&reopened, "mirror1")["support"], json!("midplane"));
    let manual_body = reopened.value("mirror1").unwrap().body().unwrap();
    manual_body.validate().unwrap();
    assert!((manual_body.volume() - full_volume).abs() < 1e-7);
}

#[test]
fn a_stamp_can_be_patterned_and_mirrored_standalone_and_in_a_group() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/stamp-dimple-sphere.json");
    let mut session = Session::default();
    run(&mut session, "open", json!({"path": fixture}));
    run(&mut session, "remove", json!({"name": "blank"}));

    let plate_vol = session.value("plate").unwrap().body().unwrap().volume();
    let single_vol = session.value("stamp").unwrap().body().unwrap().volume();
    let delta = single_vol - plate_vol;

    // 1. Rectangular pattern with suppression
    run(
        &mut session,
        "pattern_cuts",
        json!({
            "name": "grid1", "body": "stamp", "sources": ["stamp"],
            "count_x": 2, "count_y": 2, "step_x": 35, "step_y": 35,
            "instances": [{"cell": [1, 0], "suppressed": true}]
        }),
    );
    let grid_body = session.value("grid1").unwrap().body().unwrap();
    grid_body.validate().unwrap();
    assert!((grid_body.volume() - (plate_vol + 3.0 * delta)).abs() < 1e-5);
    assert_eq!(feature(&session, "grid1")["sources"], json!(["stamp"]));

    // 2. Mirror standalone stamp across a work plane
    run(&mut session, "remove", json!({"name": "grid1"}));
    run(&mut session, "add", json!({"name": "midplane", "op": "plane", "base": "yz", "offset": 100}));
    run(&mut session, "mirror_cuts", json!({"name": "mirror1", "body": "stamp", "sources": ["stamp"], "support": "midplane"}));
    let mirror_body = session.value("mirror1").unwrap().body().unwrap();
    mirror_body.validate().unwrap();
    assert!((mirror_body.volume() - (plate_vol + 2.0 * delta)).abs() < 1e-5);
    assert_eq!(feature(&session, "mirror1")["sources"], json!(["stamp"]));

    // 3. Circular pattern around a sketch-point axis
    run(&mut session, "remove", json!({"name": "mirror1"}));
    let face = feature(&session, "places")["face"].as_str().unwrap().to_owned();
    run(
        &mut session,
        "add",
        json!({
            "name": "axis_sketch", "op": "sketch", "inputs": ["plate"], "face": face,
            "sketch": {"points": {"c": [65, 50]}}
        }),
    );
    run(&mut session, "add", json!({"name": "axis1", "op": "axis", "inputs": ["axis_sketch"], "support": {"point": "c"}}));
    run(&mut session, "pattern_cuts", json!({"name": "circ1", "body": "stamp", "sources": ["stamp"], "axis": "axis1", "count": 4, "angle": 360}));
    let circ_body = session.value("circ1").unwrap().body().unwrap();
    circ_body.validate().unwrap();
    assert!((circ_body.volume() - (plate_vol + 4.0 * delta)).abs() < 1e-5);

    // 4. Feature group containing a stamp: save & reopen preserves group source
    run(&mut session, "remove", json!({"name": "circ1"}));
    run(&mut session, "feature_group", json!({"name": "group1", "members": ["stamp"]}));
    run(&mut session, "mirror_cuts", json!({"name": "mirror1", "body": "stamp", "sources": ["group1"], "support": "midplane"}));
    let grouped_hash = session.value("mirror1").unwrap().body().unwrap().hash();
    assert_eq!(feature(&session, "mirror1")["sources"], json!(["group1"]));

    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(tmp).unwrap();
    let saved = tmp.join("stamp_group_mirror.json");
    run(&mut session, "save", json!({"path": saved}));
    let mut reopened = Session::default();
    run(&mut reopened, "open", json!({"path": saved}));
    assert_eq!(feature(&reopened, "mirror1")["sources"], json!(["group1"]));
    assert_eq!(reopened.value("mirror1").unwrap().body().unwrap().hash(), grouped_hash);

    // 5. Asymmetric stamp with blank pre-cuts (tongue): mirror keeps stamp_cuts in unfold
    let tongue = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/stamp-tongue-straight.json");
    let mut ts = Session::default();
    run(&mut ts, "open", json!({"path": tongue}));
    let orig_cuts = ts.value("blank").unwrap().flat().unwrap().pieces.len();
    run(&mut ts, "remove", json!({"name": "blank"}));
    run(&mut ts, "add", json!({"name": "midplane", "op": "plane", "base": "yz", "offset": 100}));
    run(&mut ts, "mirror_cuts", json!({"name": "mirror1", "body": "stamp", "sources": ["stamp"], "support": "midplane"}));
    ts.value("mirror1").unwrap().body().unwrap().validate().unwrap();
    let tface = feature(&ts, "places")["face"].as_str().unwrap().to_owned();
    run(&mut ts, "add", json!({"name": "blank", "op": "unfold", "inputs": ["mirror1"], "face": tface, "k_factor": 0.44}));
    assert!(ts.value("blank").unwrap().flat().unwrap().pieces.len() > orig_cuts);
}

#[test]
fn a_flange_mirror_works_on_a_sheet_with_a_formed_stamp() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/stamp-dimple-sphere.json");
    let mut session = Session::default();
    run(&mut session, "open", json!({"path": fixture}));

    let stamp_blank = session.value("stamp").unwrap().blank().unwrap();
    let edge = datum_ops::flange_edges(stamp_blank)
        .into_iter()
        .find(|(_, ends)| ends[0].x.abs() < 1e-5 && ends[1].x.abs() < 1e-5)
        .map(|(id, _)| format!("{id:?}"))
        .unwrap();

    run(&mut session, "add", json!({"name": "flange1", "op": "flange", "inputs": ["stamp"], "edges": [edge], "height": 20.0, "radius": 2.0}));
    let vol_one = session.value("flange1").unwrap().body().unwrap().volume();

    run(&mut session, "mirror_cuts", json!({"name": "mirror1", "body": "flange1", "sources": ["flange1"], "auto": true}));
    let mirrored = session.value("mirror1").unwrap();
    assert!(mirrored.has_stamp(), "mirrored sheet must keep its formed stamp");
    let body = mirrored.body().unwrap();
    body.validate().unwrap();
    assert!(body.volume() > vol_one);
    let flat = mirrored.unfold_sheet(false, 0.44).unwrap();
    assert!(flat.overlaps.is_empty());
    assert_eq!(flat.bends.len(), 4, "unfold must include both mirrored flanges");
}
