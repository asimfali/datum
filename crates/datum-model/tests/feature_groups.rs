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
