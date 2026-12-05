//! Rectangular sheet-pattern instance edits in the command layer and saved models.
#![allow(clippy::unwrap_used, clippy::panic)] // helpers outside #[test] functions

use std::path::Path;

use datum_brep::Surface;
use datum_model::Session;
use datum_ops::{Flat, FlatPiece};
use serde_json::{Value, json};

fn run(session: &mut Session, command: &str, params: Value) -> Value {
    let reply = session.execute(command, &params).unwrap_or_else(|err| panic!("{command}: {err}"));
    if let Some(failed) = reply.get("failed") {
        assert_eq!(failed, &json!([]), "{command}: {reply}");
    }
    reply
}

fn fixture() -> Session {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/models/sheet_pattern_cuts.json");
    let mut session = Session::default();
    run(&mut session, "open", json!({"path": path}));
    session
}

fn blank(session: &Session) -> &Flat {
    session.value("blank").unwrap().flat().unwrap()
}

fn grid_hash(session: &Session) -> [u8; 32] {
    session.value("grid").unwrap().body().unwrap().hash()
}

#[test]
fn a_shifted_cell_crosses_the_bend_and_survives_shrinking_and_reopening() {
    let mut session = fixture();
    run(&mut session, "edit", json!({"name": "grid", "count_y": 1}));
    let original = blank(&session);
    assert_eq!(original.counts()[2], 3);
    let (source_id, source) = original
        .pieces
        .iter()
        .zip(&original.ids)
        .filter_map(|(piece, &id)| match piece {
            FlatPiece::Circle { center, .. } => Some((id, *center)),
            _ => None,
        })
        .max_by(|(_, a), (_, b)| a.x.total_cmp(&b.x))
        .unwrap();
    let bend = original.bends[0][0].x;
    let base_normal = original.frame.unwrap()[3];
    let shift = bend - (source.x - 28.0);
    assert!(shift.abs() > 1.0);
    let source_hash = session.value("punched").unwrap().body().unwrap().hash();
    let baseline_hash = grid_hash(&session);

    run(
        &mut session,
        "pattern_cuts",
        json!({
            "name": "grid", "editing": true, "sources": ["punched"],
            "count_x": 3, "count_y": 1, "step_x": -14, "step_y": 13,
            "instances": [{"cell": [2, 0], "offset": [shift, 1.0]}, {"cell": [1, 0], "suppressed": true}]
        }),
    );
    let contours = session.evaluation().sheet_pattern_contours(session.graph(), "grid").unwrap();
    let suppressed = contours.iter().find(|contour| contour.cell == [1, 0]).unwrap();
    assert!(suppressed.suppressed);
    assert!(!suppressed.segments.is_empty());
    let shifted = contours.iter().find(|contour| contour.cell == [2, 0]).unwrap();
    assert!(!shifted.suppressed);
    let elevation = shifted.segments[0][0].dot(base_normal);
    assert!(shifted.segments.iter().flatten().any(|point| (point.dot(base_normal) - elevation).abs() > 1e-7));

    let edited = blank(&session);
    assert_eq!(edited.counts()[2], 2);
    assert!(
        edited
            .pieces
            .iter()
            .zip(&edited.ids)
            .any(|(piece, &id)| { id == source_id && matches!(piece, FlatPiece::Circle { center, .. } if *center == source) })
    );
    assert!(edited.pieces.iter().any(|piece| {
        matches!(piece, FlatPiece::Circle { center, .. } if (center.x - bend).abs() < 1e-7 && (center.y - source.y - 1.0).abs() < 1e-7)
    }));
    assert!(session.value("grid").unwrap().body().unwrap().faces().iter().any(|face| matches!(face.surface, Surface::Wall(_))));
    assert_eq!(session.value("punched").unwrap().body().unwrap().hash(), source_hash);
    let edited_hash = grid_hash(&session);

    run(
        &mut session,
        "pattern_cuts",
        json!({
            "name": "grid", "editing": true, "sources": ["punched"],
            "count_x": 2, "count_y": 1, "step_x": -14, "step_y": 13
        }),
    );
    assert_eq!(blank(&session).counts()[2], 1);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("sheet_pattern_instances.json");
    run(&mut session, "save", json!({"path": path}));
    let mut reopened = Session::default();
    run(&mut reopened, "open", json!({"path": path}));
    assert_eq!(blank(&reopened).counts()[2], 1);

    run(&mut reopened, "edit", json!({"name": "grid", "count_x": 3}));
    assert_eq!(grid_hash(&reopened), edited_hash);
    run(&mut reopened, "edit", json!({"name": "grid", "instances": []}));
    assert_eq!(grid_hash(&reopened), baseline_hash);
}

#[test]
fn the_source_cell_cannot_be_overridden() {
    let mut session = fixture();
    let original_hash = grid_hash(&session);
    let error = session.execute(
        "pattern_cuts",
        &json!({
            "name": "grid", "editing": true, "sources": ["punched"],
            "count_x": 3, "count_y": 2, "step_x": -14, "step_y": 13,
            "instances": [{"cell": [0, 0], "suppressed": true}]
        }),
    );
    assert!(error.is_err(), "{error:?}");
    assert_eq!(grid_hash(&session), original_hash);
}

#[test]
fn grid_growth_adds_to_each_successive_pitch_and_combines_with_cell_offsets() {
    let mut grown = fixture();
    let grid = json!({
        "name": "grid", "editing": true, "sources": ["punched"],
        "count_x": 3, "count_y": 2, "step_x": -14, "step_y": 13
    });
    let mut params = grid.clone();
    params["grow_x"] = json!("1 + 1");
    params["instances"] = json!([{"cell": [2, 1], "offset": [1, 0.5]}]);
    run(&mut grown, "pattern_cuts", params);

    let mut manual = fixture();
    let mut params = grid;
    params["instances"] = json!([
        {"cell": [2, 0], "offset": [2, 0]},
        {"cell": [2, 1], "offset": [3, 0.5]}
    ]);
    run(&mut manual, "pattern_cuts", params);
    assert_eq!(grid_hash(&grown), grid_hash(&manual));

    let contours = |s: &Session| {
        s.evaluation()
            .sheet_pattern_contours(s.graph(), "grid")
            .unwrap()
            .into_iter()
            .map(|contour| (contour.cell, contour.segments))
            .collect::<Vec<_>>()
    };
    assert_eq!(contours(&grown), contours(&manual));
}
