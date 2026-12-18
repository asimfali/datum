//! D487 prototype benchmark: face-AABB selection on the real perforated plate. It compares the
//! full scan that recomputes bounds, interval preparation, index construction from ready
//! intervals, and linear versus indexed queries. This measures candidate selection only, not
//! plate contour construction or sectioning.
#![allow(clippy::expect_used)]

use std::hint::black_box;
use std::time::{Duration, Instant};

#[path = "support/mod.rs"]
mod support;

#[path = "support/section_candidates.rs"]
mod section_candidates;

use criterion::{Criterion, criterion_group, criterion_main};
use mcadr_graph::Evaluator;
use section_candidates::{FaceXIndex, face_x_candidates_full, face_x_intervals, linear_x_candidates};
use support::{pools, repo_root};

const MODEL: &str = "tests/models/perforation.json";
const FEATURE: &str = "perforated";
const OFFSET_MM: f64 = 5.0;

fn measure<T>(c: &mut Criterion, name: &str, work: &(impl Fn() -> T + Sync)) {
    let mut group = c.benchmark_group(name);
    group.sample_size(10);
    for (threads, pool) in pools() {
        group.bench_function(&threads, |b| {
            b.iter_custom(|iters| {
                pool.install(|| {
                    let mut total = Duration::ZERO;
                    for _ in 0..iters {
                        let start = Instant::now();
                        black_box(work());
                        total += start.elapsed();
                    }
                    total
                })
            });
        });
    }
    group.finish();
}

fn section_candidates(c: &mut Criterion) {
    let text = std::fs::read_to_string(repo_root().join(MODEL)).expect("model file");
    let graph = mcadr_model::parse(&text).expect("parse");
    let evaluation = Evaluator::default().evaluate(&graph);
    let source = graph.find(FEATURE).expect("feature");
    let body = evaluation.results[source as usize].as_ref().expect("evaluation").body().expect("body");
    let intervals = face_x_intervals(body);
    let index = FaceXIndex::from_intervals(&intervals);
    let reference = face_x_candidates_full(body, OFFSET_MM);
    assert!(!reference.is_empty(), "the plane through a row of holes selects faces");
    assert_eq!(linear_x_candidates(&intervals, OFFSET_MM), reference);
    assert_eq!(index.candidates(OFFSET_MM), reference);

    measure(c, "section_perforated_face_scan", &|| face_x_candidates_full(body, OFFSET_MM));
    measure(c, "section_perforated_face_intervals", &|| face_x_intervals(body));
    measure(c, "section_perforated_face_index_build", &|| FaceXIndex::from_intervals(&intervals));
    measure(c, "section_perforated_face_linear_query", &|| linear_x_candidates(&intervals, OFFSET_MM));
    measure(c, "section_perforated_face_index_query", &|| index.candidates(OFFSET_MM));
}

criterion_group!(benches, section_candidates);
criterion_main!(benches);
