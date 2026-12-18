// Helpers outside #[test] functions are not covered by clippy.toml's test allowances.
#![allow(clippy::unwrap_used)]

mod common;

use common::{chain, ngon, prism, turn, wide};
use mcadr_brep::BrepError;
use mcadr_graph::{EvalError, Evaluator, Graph, GraphError, Op};
use mcadr_math::expr::Num;
use mcadr_math::{Vec2, Vec3};
use mcadr_ops::{BendPosition, BendRelief, Closing, Extent, FaceTo, Relief, WallTo};

fn hashes(g: &Graph, ev: &Evaluator) -> Vec<[u8; 32]> {
    ev.evaluate(g).results.into_iter().map(|r| r.unwrap().hash()).collect()
}

/// A flange on its sheet reaching a face of the body named `from` (D305).
fn flange_to_face(from: &str) -> Op {
    Op::Flange {
        path: false,
        edges: Vec::new(),
        height: Some(5.0.into()),
        height_along: false,
        angle: 90.0.into(),
        radius: None,
        flip: false,
        relief: Relief::Square,
        relief_diameter: None,
        k_factor: None,
        corner: Closing::Open,
        corner_gap: None,
        level_walls: false,
        extent: Extent::Edge,
        bend_relief: BendRelief::None,
        bend_relief_width: None,
        bend_relief_depth: None,
        bend_position: BendPosition::Outside,
        to: WallTo::default(),
        to_face: Some(FaceTo { face: "0123456789abcdef0123456789abcdef".into(), from: from.into(), gap: 0.0.into() }),
    }
}

#[test]
fn requested_roots_keep_order_and_cache_only_their_dependencies() {
    let (graph, _) = chain(4);
    let evaluator = Evaluator::default();
    let selected = evaluator.evaluate_roots(&graph, &[2, 0, 2]);
    let all = evaluator.evaluate(&graph);
    assert_eq!((all.computed, all.reused), (2, 3));
    assert_eq!(selected.len(), 3);
    for (value, index) in selected.iter().zip([2, 0, 2]) {
        assert_eq!(value.as_ref().unwrap().hash(), all.results[index].as_ref().unwrap().hash());
    }
}

#[test]
fn requested_roots_repeat_skip_unrelated_bodies_and_reuse_the_cache() {
    let mut graph = Graph::default();
    let sketch = graph
        .add(
            "sketch",
            Op::Sketch { sketch: Default::default(), plane: None, face: None, k_factor: None, flat: None, project: Default::default() },
            &[],
        )
        .unwrap();
    let body = graph.add("body", prism(ngon(4, 5.0)), &[]).unwrap();
    let moved = graph.add("moved", turn(15.0, Vec3::ZERO), &[body]).unwrap();
    let evaluator = Evaluator::default();
    let first = evaluator.evaluate_roots(&graph, &[sketch, sketch]);
    assert_eq!(first.len(), 2);
    let value = first[0].as_ref().unwrap();
    assert!(value.sketch().is_some());
    assert!(std::sync::Arc::ptr_eq(value, first[1].as_ref().unwrap()), "a repeated root returns the same cached value");
    // Evaluating the whole graph afterwards computes only the unrelated body branch.
    let all = evaluator.evaluate(&graph);
    assert_eq!((all.computed, all.reused), (2, 1));
    assert!(all.results[moved as usize].is_ok());
    let again = evaluator.evaluate_roots(&graph, &[moved, sketch, moved]);
    assert!(std::sync::Arc::ptr_eq(again[0].as_ref().unwrap(), again[2].as_ref().unwrap()));
    assert!(std::sync::Arc::ptr_eq(again[1].as_ref().unwrap(), value));
    let unknown = evaluator.evaluate_roots(&graph, &[sketch, 99]);
    assert!(unknown[0].is_ok());
    assert!(matches!(&unknown[1], Err(EvalError::Input(message)) if message.contains("unknown node")));
}

#[test]
fn chain_evaluates_and_keeps_volume() {
    let (g, last) = chain(10);
    let e = Evaluator::default().evaluate(&g);
    assert_eq!((e.computed, e.reused), (11, 0));
    let volume = |r: &Result<mcadr_graph::ValueRef, _>| r.as_ref().unwrap().body().unwrap().volume();
    let (base, end) = (volume(&e.results[0]), volume(&e.results[last as usize]));
    assert!((end - base).abs() <= 1e-12 * base);
}

/// C2: an edit at the end of a long history recomputes one node.
#[test]
fn editing_the_last_node_recomputes_only_it() {
    let (mut g, last) = chain(200);
    let ev = Evaluator::default();
    ev.evaluate(&g);
    g.set_op(last, turn(0.75, Vec3::new(1.0, 0.0, 0.0))).unwrap();
    let e = ev.evaluate(&g);
    assert_eq!((e.computed, e.reused), (1, 200));
    // Undo: the old parameters are still cached.
    g.set_op(last, turn(0.5, Vec3::new(1.0, 0.0, 0.0))).unwrap();
    assert_eq!(ev.evaluate(&g).computed, 0);
}

/// Different parameters, identical body: nodes below are not recomputed.
#[test]
fn early_cutoff_stops_at_an_unchanged_body() {
    let identity = |axis| Op::Transform { translate: [0.0.into(), 0.0.into(), 0.0.into()], axis, angle_deg: 0.0.into() };
    let mut g = Graph::default();
    let p = g.add("p", prism(ngon(6, 1.0)), &[]).unwrap();
    let a = g.add("a", identity(Vec3::new(0.0, 0.0, 1.0)), &[p]).unwrap();
    g.add("b", turn(30.0, Vec3::ZERO), &[a]).unwrap();
    let ev = Evaluator::default();
    ev.evaluate(&g);
    g.set_op(a, identity(Vec3::new(1.0, 0.0, 0.0))).unwrap();
    let e = ev.evaluate(&g);
    assert_eq!((e.computed, e.reused), (1, 2));
}

#[test]
fn a_path_flange_follows_group_edits_on_its_own_body() {
    let mut g = Graph::default();
    let polygon = [[0.0, 0.0], [40.0, 0.0], [40.0, 30.0], [0.0, 30.0]].map(|[x, y]| Vec2::new(x, y)).to_vec();
    let base = g.add("sheet", Op::Prism { polygon, z0: 0.0.into(), z1: 2.0.into() }, &[]).unwrap();
    let copy = g.add("copy", turn(0.0, Vec3::ZERO), &[base]).unwrap();
    let ev = Evaluator::default();
    let model = ev.evaluate(&g);
    let body = model.results[base as usize].as_ref().unwrap().body().unwrap();
    let edges: Vec<_> = body
        .edges()
        .iter()
        .filter(|edge| {
            let a = &body.half_edges()[edge.half as usize];
            let b = &body.half_edges()[a.twin as usize];
            [a.origin, b.origin].into_iter().all(|i| body.point(i).z == 2.0)
        })
        .map(|edge| format!("{:?}", edge.id))
        .collect();
    let group_op = |i: usize| Op::FeatureGroup { edges: vec![edges[i].clone()] };
    let group = g.add("group", group_op(0), &[base]).unwrap();
    let flange: Op = serde_json::from_value(serde_json::json!({"op": "flange", "path": true, "height": 5.0, "radius": 2.0})).unwrap();
    let valid = g.add("rim", flange.clone(), &[base, group]).unwrap();
    let mismatched = g.add("wrong_body", flange, &[copy, group]).unwrap();
    let first = ev.evaluate(&g);
    let first_body = first.results[valid as usize].as_ref().unwrap().body().unwrap();
    assert!(matches!(&first.results[mismatched as usize], Err(EvalError::Op(BrepError::LostReference(_)))));

    g.set_op(group, group_op(1)).unwrap();
    let second = ev.evaluate(&g);
    let second_body = second.results[valid as usize].as_ref().unwrap().body().unwrap();
    assert_ne!(first_body.hash(), second_body.hash());
}

#[test]
fn failures_name_their_cause() {
    let mut g = Graph::default();
    let p = g.add("flat", Op::Prism { polygon: ngon(4, 1.0), z0: 1.0.into(), z1: 1.0.into() }, &[]).unwrap();
    g.add("moved", turn(10.0, Vec3::ZERO), &[p]).unwrap();
    let e = Evaluator::default().evaluate(&g);
    assert!(matches!(e.results[0], Err(EvalError::Op(BrepError::Degenerate(_)))));
    assert_eq!(e.results[1], Err(EvalError::Input("flat".into())));
}

/// A failed feature shows the last good state before it: the bodies it took, unless a feature
/// that did not fail uses them.
#[test]
fn a_failure_shows_the_last_good_state() {
    let bad = Op::Transform { translate: [0.0.into(), 0.0.into(), 0.0.into()], axis: Vec3::new(0.0, 0.0, 1.0), angle_deg: Num::Expr("nope".into()) };
    let mut g = Graph::default();
    let p = g.add("p", prism(ngon(4, 1.0)), &[]).unwrap();
    let a = g.add("a", bad.clone(), &[p]).unwrap();
    let b = g.add("b", turn(10.0, Vec3::ZERO), &[a]).unwrap();
    let q = g.add("q", prism(ngon(5, 1.0)), &[]).unwrap();
    let c = g.add("c", turn(10.0, Vec3::ZERO), &[q]).unwrap();
    let d = g.add("d", bad, &[q]).unwrap();
    let e = Evaluator::default().evaluate(&g);
    assert!(e.results[b as usize].is_err() && e.results[d as usize].is_err());
    // `b` failed through `a`: `p` stands for it; `q` goes on in `c`, so `d` shows nothing.
    assert_eq!(e.last_good(&g), [(p, b), (c, c)]);
}

/// A flange reads the face of another body, it does not take it apart (D305): the body stays what
/// the model ends in, as the body a work plane is on does.
#[test]
fn a_flange_to_a_face_leaves_the_body_it_reads_a_final() {
    let mut g = Graph::default();
    let sheet = g.add("sheet", prism(ngon(4, 10.0)), &[]).unwrap();
    let other = g.add("other", prism(ngon(4, 10.0)), &[]).unwrap();
    let f = g.add("flange", flange_to_face("other"), &[sheet, other]).unwrap();
    assert!(g.users()[other as usize].is_empty());
    assert_eq!(g.users()[sheet as usize], [f]);
    assert_eq!(g.finals(), [other, f]);
}

#[test]
fn bad_graphs_are_refused() {
    let mut g = Graph::default();
    let p = g.add("p", prism(vec![Vec2::new(0.0, 0.0), Vec2::new(1.0, 0.0), Vec2::new(0.0, 1.0)]), &[]).unwrap();
    assert_eq!(g.add("p", prism(ngon(3, 1.0)), &[]), Err(GraphError::DuplicateName("p".into())));
    assert!(matches!(g.add("t", turn(1.0, Vec3::ZERO), &[]), Err(GraphError::Arity { .. })));
    assert!(matches!(g.add("t", turn(1.0, Vec3::ZERO), &[p + 1]), Err(GraphError::UnknownInput { .. })));
}

#[test]
fn changing_an_operation_and_its_inputs_is_atomic() {
    let mut g = Graph::default();
    let p = g.add("p", prism(ngon(4, 10.0)), &[]).unwrap();
    let reflector = g.add("reflector", prism(ngon(3, 10.0)), &[]).unwrap();
    let original = Op::Mirror { base: Some(mcadr_ops::OriginPlane::Yz), face: None, turn: None };
    let mirror = g.add("mirror", original, &[p]).unwrap();
    let after = g.add("after", turn(5.0, Vec3::ZERO), &[mirror]).unwrap();
    let plane = Op::Mirror { base: None, face: Some("face".into()), turn: None };
    let before = g.nodes()[mirror as usize].clone();
    assert!(matches!(g.set_operation(mirror, plane.clone(), &[p, after]), Err(GraphError::UnknownInput { .. })));
    assert_eq!(g.nodes()[mirror as usize], before);
    g.set_operation(mirror, plane.clone(), &[p, reflector]).unwrap();
    let changed = &g.nodes()[mirror as usize];
    assert_eq!(changed.id, before.id);
    assert_eq!(changed.op, plane);
    assert_eq!(changed.inputs, [p, reflector]);
    assert_eq!(g.nodes()[after as usize].inputs, [mirror]);
}

/// C4: bit-identical results for any thread count.
#[test]
fn results_do_not_depend_on_thread_count() {
    let g = wide(64, 24);
    let run = |threads| {
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
        pool.install(|| hashes(&g, &Evaluator::default()))
    };
    let one = run(1);
    assert_eq!(run(4), one);
    assert_eq!(run(16), one);
}
