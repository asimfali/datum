//! Drawing projection benchmarks: a cold sheet layout that prepares geometry once for three
//! automatic views, and repeated layout edits on a warmed session that must reuse it. Each on one
//! thread and on all threads.
#![allow(clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use criterion::{Criterion, criterion_group, criterion_main};
use mcadr_drawing::font::FontStore;
use mcadr_graph::Evaluator;
use mcadr_model::Session;
use mcadr_model::drawing::{DrawingView, layout_graph_sheets};
use rayon::ThreadPool;
use serde_json::{Value, json};

const MODELS: [(&str, &str, &str); 2] = [("flange", "flange.json", "flange"), ("perforated", "perforation.json", "perforated")];

fn pools() -> Vec<(String, ThreadPool)> {
    let all = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mut threads = vec![1, all];
    threads.sort_unstable();
    threads.dedup();
    threads.into_iter().map(|n| (format!("threads={n}"), rayon::ThreadPoolBuilder::new().num_threads(n).build().expect("thread pool"))).collect()
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().and_then(Path::parent).expect("workspace root").to_path_buf()
}

fn fonts() -> FontStore {
    FontStore::load_dirs(&[repo_root().join("fonts")]).expect("fonts")
}

/// A reference model with a standalone ESKD A4 sheet over its final body.
fn model(file: &str, final_feature: &str) -> Value {
    let text = std::fs::read_to_string(repo_root().join("tests/models").join(file)).expect("model file");
    let mut model: Value = serde_json::from_str(&text).expect("model JSON");
    model["features"].as_array_mut().expect("features").push(json!({
        "name": "drawing_sheet",
        "op": "drawing_sheet",
        "inputs": [final_feature],
        "standard": "ESKD",
        "format": "A4"
    }));
    model
}

fn first_calculation(c: &mut Criterion) {
    let fonts = fonts();
    for &(name, file, final_feature) in &MODELS {
        let model = model(file, final_feature);
        let graph = mcadr_model::parse(&model.to_string()).expect("parse");
        let evaluation = Evaluator::default().evaluate(&graph);
        let mut group = c.benchmark_group(format!("drawing_first_{name}"));
        group.sample_size(10);
        for (threads, pool) in pools() {
            group.bench_function(&threads, |b| {
                b.iter(|| {
                    let pages = pool.install(|| layout_graph_sheets(&graph, &evaluation, None, &BTreeMap::new(), &fonts)).expect("layout");
                    std::hint::black_box(pages.len())
                });
            });
        }
        group.finish();
    }
}

fn open_session(model: &Value, name: &str) -> (Session, Vec<DrawingView>) {
    let dir = std::env::temp_dir().join(format!("mcadr-drawing-bench-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("model.json");
    std::fs::write(&path, model.to_string()).expect("write model");
    let mut session = Session::default();
    session.execute("open", &json!({"path": path.display().to_string()})).expect("open model");
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_dir(&dir);
    let (pages, _) = session.drawing_pages().expect("initial pages");
    let views = pages[0].views.clone();
    assert_eq!(views.len(), 3, "{name}: automatic sheet uses three views");
    (session, views)
}

fn shifted(base: &[DrawingView], offset: f64) -> Vec<DrawingView> {
    base.iter()
        .map(|view| {
            let mut view = *view;
            view.origin[0] += offset;
            view
        })
        .collect()
}

fn repeat_edits(c: &mut Criterion) {
    for &(name, file, final_feature) in &MODELS {
        let model = model(file, final_feature);
        let (mut session, base) = open_session(&model, name);
        // The warmed session has every direction cached; a layout edit must not project again.
        let probe = shifted(&base, 1.0);
        session.execute("set_drawing_views", &json!({"sheet": "drawing_sheet", "views": probe})).expect("probe edit");
        let _ = session.drawing_pages().expect("probe pages");
        assert_eq!(session.drawing_projection_counts().0, 0, "{name}: a layout edit must not re-project");
        let mut group = c.benchmark_group(format!("drawing_repeat_{name}"));
        group.sample_size(10);
        for (threads, pool) in pools() {
            let mut iteration = 0u64;
            group.bench_function(&threads, |b| {
                b.iter(|| {
                    let offset = if iteration.is_multiple_of(2) { 0.0 } else { 1.0 };
                    iteration += 1;
                    let views = shifted(&base, offset);
                    let pages = pool.install(|| {
                        session.execute("set_drawing_views", &json!({"sheet": "drawing_sheet", "views": views})).expect("set_drawing_views");
                        session.drawing_pages().expect("pages")
                    });
                    std::hint::black_box(pages.0.len())
                });
            });
        }
        group.finish();
    }
}

criterion_group!(benches, first_calculation, repeat_edits);
criterion_main!(benches);
