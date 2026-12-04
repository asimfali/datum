#![allow(clippy::unwrap_used)] // Test helpers require successful model evaluation.

use datum_brep::Surface;
use datum_model::Session;
use serde_json::{Value, json};

fn cylinder_face(session: &Session, cylindrical: bool) -> String {
    let index = session.graph().find("boss").unwrap() as usize;
    let body = session.evaluation().results[index].as_ref().unwrap().body().unwrap();
    let face = body.faces().iter().find(|f| matches!(f.surface, Surface::Cylinder(_)) == cylindrical).unwrap();
    format!("{:?}", face.id)
}

fn axis(session: &Session, name: &str) -> Value {
    session.inspect()["features"].as_array().unwrap().iter().find(|f| f["name"] == name).unwrap()["status"]["axis"].clone()
}

#[test]
fn work_axes_follow_their_supports_and_leave_the_body_visible() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/work_axis.json");
    let mut session = Session::default();
    session.execute("open", &json!({"path": path})).unwrap();
    let face = cylinder_face(&session, true);
    session.execute("add", &json!({"name": "face_axis", "op": "axis", "inputs": ["boss"], "support": {"face": face}})).unwrap();
    let expected = |z: f64| json!({"origin": [3.0, 4.0, z], "direction": [0.0, 0.0, 1.0]});
    assert_eq!(axis(&session, "point_axis"), expected(7.0));
    assert_eq!(axis(&session, "face_axis"), expected(7.0));
    assert!(session.graph().finals().contains(&session.graph().find("boss").unwrap()));

    session.execute("edit", &json!({"name": "datum_plane", "offset": 12})).unwrap();
    assert_eq!(axis(&session, "point_axis"), expected(12.0));
    assert_eq!(axis(&session, "face_axis"), expected(12.0));

    let cap = cylinder_face(&session, false);
    let reply = session.execute("add", &json!({"name": "cap_axis", "op": "axis", "inputs": ["boss"], "support": {"face": cap}})).unwrap();
    let error = reply["failed"][0]["error"].as_str().unwrap();
    assert!(error.contains("requires a cylindrical face"), "{error}");
}
