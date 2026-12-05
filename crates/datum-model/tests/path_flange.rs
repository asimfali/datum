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
