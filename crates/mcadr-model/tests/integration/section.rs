//! Prototype face-AABB selection on the real perforated plate (D487): full scan, linear scan
//! over prepared intervals and the interval index must return the same ordered face indices.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "../../benches/support/section_candidates.rs"]
mod section_candidates;

use mcadr_graph::Evaluator;
use section_candidates::{FaceXIndex, face_x_candidates_full, face_x_intervals, linear_x_candidates};

#[test]
fn face_aabb_candidates_match_across_all_three_methods_on_perforation() {
    let graph = mcadr_model::parse(include_str!("../../../../tests/models/perforation.json")).unwrap();
    let evaluation = Evaluator::default().evaluate(&graph);
    let source = graph.find("perforated").unwrap();
    let body = evaluation.results[source as usize].as_ref().unwrap().body().unwrap();
    assert_eq!(body.faces().len(), 60_006);
    let intervals = face_x_intervals(body);
    assert_eq!(intervals.len(), 60_006);
    let index = FaceXIndex::from_intervals(&intervals);
    let through_row = face_x_candidates_full(body, 5.0);
    assert_eq!(through_row.len(), 204, "the plane through the hole centers selects 204 faces of 60_006");
    assert_eq!(linear_x_candidates(&intervals, 5.0), through_row);
    assert_eq!(index.candidates(5.0), through_row);

    for (offset, expected) in [(5.0, Some(204)), (0.0, None), (1000.0, None), (1000.5, Some(0)), (7.3, None)] {
        let full = face_x_candidates_full(body, offset);
        let linear = linear_x_candidates(&intervals, offset);
        let indexed = index.candidates(offset);
        if let Some(expected) = expected {
            assert_eq!(full.len(), expected, "candidate count at x = {offset}");
        }
        assert!(full.windows(2).all(|window| window[0] < window[1]), "strictly ascending face indices at x = {offset}");
        assert_eq!(linear, full, "linear intervals at x = {offset}");
        assert_eq!(indexed, full, "index query at x = {offset}");
    }
    let left_boundary = face_x_candidates_full(body, 0.0);
    assert!(!left_boundary.is_empty(), "the closed predicate includes faces touching x = 0");
    let right_boundary = face_x_candidates_full(body, 1000.0);
    assert!(!right_boundary.is_empty(), "the closed predicate includes faces touching x = 1000");
    let off_center = face_x_candidates_full(body, 7.3);
    assert!(!off_center.is_empty(), "an off-center plane selects faces");
    assert!(face_x_candidates_full(body, 1000.5).is_empty());
}
